//! The mapped vector file and the exact scan over it.
//!
//! `unsafe` is here and only here: the map itself. Reading the rows is safe code over the mapped bytes.

use crate::error::{Error, Result};
use crate::vecfile::{self, DIM, HEADER_BYTES, ROW_BYTES};
use half::f16;
use half::slice::HalfFloatSliceExt;
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::fs::File;
use std::path::Path;

/// Rows scored between two partial sums. The sums are added block by block in order, so a scan gives the same
/// answer with any number of threads.
const BLOCK_ROWS: usize = 1024;

/// A set of row numbers, one bit each: 300,000 rows take 37 KB.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowMask {
    words: Vec<u64>,
    len: usize,
}

impl RowMask {
    /// A mask over `len` rows with none set.
    pub fn empty(len: usize) -> Self {
        RowMask {
            words: vec![0; len.div_ceil(64)],
            len,
        }
    }

    /// Sets a row; a row past the end is ignored (the index grew after the mask was made).
    pub fn set(&mut self, row: usize) {
        if row < self.len {
            self.words[row / 64] |= 1 << (row % 64);
        }
    }

    pub fn get(&self, row: usize) -> bool {
        row < self.len && self.words[row / 64] & (1 << (row % 64)) != 0
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn count(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }
}

/// One scored row. `a > b` means `a` ranks first: a higher score, and for equal scores the lower row, which is what the
/// Swift engine does (it walks the rows in order and keeps the first of equals).
#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub row: usize,
    pub score: f32,
}

impl PartialEq for Hit {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Hit {}
impl PartialOrd for Hit {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Hit {
    fn cmp(&self, other: &Self) -> Ordering {
        self.score
            .total_cmp(&other.score)
            .then(other.row.cmp(&self.row))
    }
}

/// What the scores of all live rows add up to. Swift's meaning score is each cosine's distance from the mean, in
/// standard deviations of all of them, so the engine needs these and not only the top few.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScoreStats {
    pub count: u64,
    pub sum: f64,
    pub sum_sq: f64,
}

impl ScoreStats {
    pub fn mean(&self) -> f64 {
        self.sum / self.count.max(1) as f64
    }

    /// The population standard deviation.
    pub fn std_dev(&self) -> f64 {
        let n = self.count.max(1) as f64;
        let mean = self.sum / n;
        (self.sum_sq / n - mean * mean).max(0.0).sqrt()
    }

    fn add(&mut self, other: ScoreStats) {
        self.count += other.count;
        self.sum += other.sum;
        self.sum_sq += other.sum_sq;
    }
}

#[derive(Clone, Debug)]
pub struct Nearest {
    /// Best first.
    pub hits: Vec<Hit>,
    /// Over every live row, whatever the filter says, except the rows of descriptions (a model's guess of a document,
    /// not part of what the pages' scores are measured against; see [`VectorMap::is_apart`]). They can still be hits.
    pub stats: ScoreStats,
}

/// The rows a snapshot may read, as the file holds them.
pub struct VectorMap {
    map: Option<memmap2::Mmap>,
    rows: usize,
    dead: RowMask,
    /// The rows of descriptions: scored and returned like any row, but left out of the statistics.
    apart: RowMask,
}

impl VectorMap {
    /// Whether `file` is long enough to hold `rows` rows: the check that comes before anything is allocated for them.
    pub(crate) fn check_size(file: &File, path: &Path, rows: u64) -> Result<()> {
        let bytes = vecfile::bytes_for(rows);
        let size = file
            .metadata()
            .map_err(|e| Error::io(format!("reading {}", path.display()), e))?
            .len();
        if size < bytes {
            return Err(Error::Corrupt {
                detail: format!(
                    "{} has {size} bytes, the index counts {rows} rows ({bytes} bytes)",
                    path.display()
                ),
                set_aside: None,
            });
        }
        Ok(())
    }

    /// Maps the first `rows` rows of `file`, the ones SQLite says are committed, and nothing after them.
    pub(crate) fn open(
        file: &File,
        path: &Path,
        rows: u64,
        dead: RowMask,
        apart: RowMask,
    ) -> Result<Self> {
        let bytes = vecfile::bytes_for(rows);
        let size = file
            .metadata()
            .map_err(|e| Error::io(format!("reading {}", path.display()), e))?
            .len();
        if size < bytes {
            return Err(Error::Corrupt {
                detail: format!(
                    "{} has {size} bytes, the index counts {rows} rows ({bytes} bytes)",
                    path.display()
                ),
                set_aside: None,
            });
        }
        let rows = usize::try_from(rows).map_err(|_| Error::Invalid("too many rows".into()))?;
        if rows == 0 {
            return Ok(VectorMap {
                map: None,
                rows: 0,
                dead,
                apart,
            });
        }
        // SAFETY: the map is read-only and covers exactly the committed prefix of the file (`bytes` <= `size`, checked
        // above). Nothing in this crate changes that prefix: the writer appends past it, and cuts a leftover tail only
        // down to the committed length, never into it. A compaction writes a new file and unlinks this one, and an
        // unlinked file stays mapped on Unix. The one thing that can't be ruled out from here is another program
        // truncating the file below `bytes` while it is mapped: reading a page past the new end then raises SIGBUS.
        // The file lives in a folder only this program writes to; that is the assumption.
        let map = unsafe {
            memmap2::MmapOptions::new()
                .len(bytes as usize)
                .map(file)
                .map_err(|e| Error::io(format!("mapping {}", path.display()), e))?
        };
        let me = VectorMap {
            map: Some(map),
            rows,
            dead,
            apart,
        };
        // Alignment and length are checked once here, so `halves` can't fail later.
        if bytemuck::try_cast_slice::<u8, f16>(me.body()).is_err() {
            return Err(Error::Corrupt {
                detail: format!("{} is not aligned for float16 rows", path.display()),
                set_aside: None,
            });
        }
        Ok(me)
    }

    fn body(&self) -> &[u8] {
        match &self.map {
            Some(m) => &m[HEADER_BYTES..],
            None => &[],
        }
    }

    fn halves(&self) -> &[f16] {
        // Checked in `open`; a map that failed the check was never returned.
        bytemuck::try_cast_slice(self.body()).unwrap_or(&[])
    }

    /// Rows in the map, dead ones included.
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Rows that belong to a stretch.
    pub fn live_rows(&self) -> usize {
        self.rows - self.dead.count().min(self.rows)
    }

    /// Whether a row holds a description: kept out of the statistics of every scan.
    pub fn is_apart(&self, row: usize) -> bool {
        self.apart.get(row)
    }

    pub fn is_live(&self, row: usize) -> bool {
        row < self.rows && !self.dead.get(row)
    }

    /// One row's 768 numbers, straight from the map.
    pub fn row(&self, row: usize) -> Option<&[f16]> {
        let all = self.halves();
        all.get(row * DIM..row * DIM + DIM)
    }

    /// The rows as one slice of `rows() * 768` numbers.
    pub fn all(&self) -> &[f16] {
        self.halves()
    }

    /// The `k` live rows nearest `query` (by dot product, so the vectors are expected to have length 1), best first,
    /// among the rows `filter` allows (`None`: all). The scan is exact. `threads` is how many threads to use; the result
    /// doesn't depend on it. Equal scores rank the lower row first. `k` is limited to the number of rows.
    ///
    /// Rows that score as something that isn't a finite number (a damaged file) rank after every other row and are
    /// left out of the statistics.
    ///
    /// Errors: a query with a number that isn't finite, and a filter that isn't one bit per row.
    pub fn try_nearest(
        &self,
        query: &[f32; DIM],
        k: usize,
        threads: usize,
        filter: Option<&RowMask>,
    ) -> Result<Nearest> {
        if query.iter().any(|x| !x.is_finite()) {
            return Err(Error::Invalid(
                "the query has a number that isn't finite".into(),
            ));
        }
        if let Some(f) = filter
            && f.len() != self.rows
        {
            return Err(Error::Invalid(format!(
                "the filter covers {} rows, the index has {}",
                f.len(),
                self.rows
            )));
        }
        Ok(self.scan(query, k.min(self.rows), threads, filter))
    }

    /// Same as `try_nearest`.
    pub fn nearest(
        &self,
        query: &[f32; DIM],
        k: usize,
        threads: usize,
        filter: Option<&RowMask>,
    ) -> Result<Nearest> {
        self.try_nearest(query, k, threads, filter)
    }

    fn scan(
        &self,
        query: &[f32; DIM],
        k: usize,
        threads: usize,
        filter: Option<&RowMask>,
    ) -> Nearest {
        let blocks = self.rows.div_ceil(BLOCK_ROWS);
        let threads = threads.clamp(1, blocks.max(1));
        let halves = self.halves();
        let scan = |from_block: usize, to_block: usize| {
            scan_blocks(
                halves,
                self.rows,
                (&self.dead, &self.apart),
                filter,
                query,
                k,
                from_block,
                to_block,
            )
        };
        let parts: Vec<Part> = if threads == 1 {
            vec![scan(0, blocks)]
        } else {
            std::thread::scope(|s| {
                let handles: Vec<_> = (0..threads)
                    .map(|t| {
                        let (from, to) = (blocks * t / threads, blocks * (t + 1) / threads);
                        let scan = &scan;
                        s.spawn(move || scan(from, to))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| match h.join() {
                        Ok(part) => part,
                        // A panic in a scan thread is a bug in the scan: show it, don't turn it into "nothing found".
                        Err(panic) => std::panic::resume_unwind(panic),
                    })
                    .collect()
            })
        };
        let mut stats = ScoreStats::default();
        let mut hits: Vec<Hit> = Vec::new();
        for part in parts {
            for block in part.blocks {
                stats.add(block);
            }
            hits.extend(part.hits);
        }
        hits.sort_by(|a, b| b.cmp(a));
        hits.truncate(k);
        Nearest { hits, stats }
    }
}

struct Part {
    blocks: Vec<ScoreStats>,
    hits: Vec<Hit>,
}

// One block range of one scan: everything it reads is passed in, so the threads share nothing mutable.
#[expect(clippy::too_many_arguments)]
fn scan_blocks(
    halves: &[f16],
    rows: usize,
    (dead, apart): (&RowMask, &RowMask),
    filter: Option<&RowMask>,
    query: &[f32; DIM],
    k: usize,
    from_block: usize,
    to_block: usize,
) -> Part {
    let mut heap: BinaryHeap<Reverse<Hit>> = BinaryHeap::with_capacity(k.min(4096) + 1);
    let mut blocks = Vec::with_capacity(to_block.saturating_sub(from_block));
    let mut scratch = [0f32; DIM];
    for block in from_block..to_block {
        let mut stats = ScoreStats::default();
        let end = ((block + 1) * BLOCK_ROWS).min(rows);
        for row in block * BLOCK_ROWS..end {
            if dead.get(row) {
                continue;
            }
            let mut score = dot(&halves[row * DIM..(row + 1) * DIM], query, &mut scratch);
            if score.is_finite() {
                if !apart.get(row) {
                    stats.count += 1;
                    stats.sum += f64::from(score);
                    stats.sum_sq += f64::from(score) * f64::from(score);
                }
            } else {
                // Not a number (a damaged row): last of all, and not part of the distribution.
                score = f32::NEG_INFINITY;
            }
            if k == 0 || filter.is_some_and(|f| !f.get(row)) {
                continue;
            }
            let hit = Hit { row, score };
            if heap.len() < k {
                heap.push(Reverse(hit));
            } else if heap.peek().is_some_and(|Reverse(worst)| hit > *worst) {
                heap.pop();
                heap.push(Reverse(hit));
            }
        }
        blocks.push(stats);
    }
    Part {
        blocks,
        hits: heap.into_iter().map(|Reverse(h)| h).collect(),
    }
}

/// Dot product of a stored row with the query. Eight independent sums let the compiler use the vector unit; their
/// order is fixed, so the score of a row never depends on the thread that computed it.
#[inline]
fn dot(row: &[f16], query: &[f32; DIM], scratch: &mut [f32; DIM]) -> f32 {
    row.convert_to_f32_slice(scratch);
    let mut acc = [0f32; 8];
    let (rows, _) = scratch.as_chunks::<8>();
    let (queries, _) = query.as_chunks::<8>();
    for (r, q) in rows.iter().zip(queries) {
        for lane in 0..8 {
            acc[lane] += r[lane] * q[lane];
        }
    }
    ((acc[0] + acc[4]) + (acc[1] + acc[5])) + ((acc[2] + acc[6]) + (acc[3] + acc[7]))
}

/// The row's bytes as they are written: little-endian float16.
pub fn encode_row(vector: &[f32], out: &mut Vec<u8>) {
    debug_assert_eq!(vector.len(), DIM);
    for &x in vector {
        out.extend_from_slice(&f16::from_f32(x).to_le_bytes());
    }
    debug_assert_eq!(out.len() % ROW_BYTES, 0);
}
