//! The meaning stage of indexing: the stretches that were committed with their words and still owe a vector are encoded,
//! and their vectors are committed. See `indexer.rs` for the whole picture.
//!
//! ```text
//!  owed contents ─► (read back from the index: the text of each stretch as it was cut, its title)
//!                        │  prompts made as the one-stage engine made them
//!                        ▼
//!                  batches for the encoder ◄── the governor is asked before EVERY batch
//!                        │
//!                        ▼
//!                  commit: the vectors of the contents that are whole, one transaction
//! ```
//!
//! **What the encoder is given.** The text comes from the index, not from the file again: it is the stretch as the words
//! stage cut it (`Snapshot::stretch` gives the same bytes), so a file that was edited since cannot put other text under
//! the words it was found by, and the file is read once. The prompt is `title: <title> | text: <text>`, the same
//! function the words stage's cut was prepared with. A file that changed since is pending again, as any changed file is;
//! its old content, if no other file shares it, is nobody's and is not encoded.
//!
//! **Order.** The contents of files a person just changed go first (`Indexer::meaning_fresh`), then the rest in the order
//! their words were committed, which is the order the files were read in. Between two batches the stage gives way to a
//! stop, a sync, a file waiting to be read, and fresh work on the other index.
//!
//! **Limits.** At most `MEANING_CONTENTS` contents and about `Settings::commit_stretches` stretches are held at a time
//! (one content past it, if it alone is bigger: at most `store::MAX_BATCH_STRETCHES`); the governor's batch sizes, rests
//! and gates apply as they always did; a commit is made at least every `Settings::commit_every`.

use crate::encoder::{Encoder, EncoderSource, Prepared};
use crate::error::{Error, Result};
use crate::host::Host;
use crate::indexer::{Asked, Indexer, RunEnd, Stage};
use engine::query;
use governor::{BatchCost, Work};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::time::Duration;
use store::{NewVectors, Owed};

/// Contents read back from the index at a time.
const MEANING_CONTENTS: usize = 64;

/// How often the count of contents waiting for their vectors is read in full while payments go on (reading it takes
/// time in proportion to the whole debt: 91 ms for 300,000 stretches, measured 2026-12-12).
const WAITING_EVERY: Duration = Duration::from_secs(5);

/// How the meaning stage ended.
pub(crate) enum Meaning {
    /// Nothing is owed that this run may pay.
    Done,
    /// A file turned up that waits to be read: the words stage goes first.
    MoreWords,
    /// The run ends, for this reason.
    End(RunEnd),
}

/// A content's stretches on their way through the encoder.
struct Item {
    content: i64,
    fresh: bool,
    /// The stretches' ids, in order.
    ids: Vec<i64>,
    /// Which of them are descriptions a model wrote (the describe-documents level).
    description: Vec<bool>,
    /// Which of them the encoder refused and the index has given up on (only ever descriptions): they get no vector and
    /// the rest of the content is paid without them.
    skipped: Vec<bool>,
    prompts: Vec<String>,
    /// The tokens of each prompt, made once, when the packer first looked at it, and dropped when its vector is made (or
    /// the content is given up or committed). So only stretches that were looked at and not yet embedded hold any: the
    /// ones of a batch that failed (at most the encoder's number of texts) and the one that did not fit the last
    /// batch. Never more than 2,048 tokens (8 KB) each, and the stretches loaded at a time are at most
    /// `store::MAX_BATCH_STRETCHES`, so at most 32 MB in the worst case, a few hundred KB in practice.
    tokens: Vec<Option<Vec<i32>>>,
    vectors: Vec<Option<Vec<f32>>>,
    /// Stretches still to encode.
    remaining: usize,
    /// The encoder has done at least one of them.
    started: bool,
    /// The encoder refused a stretch: the content is given up with this reason.
    failed: Option<String>,
    /// Committed (or given up).
    done: bool,
}

/// What is loaded: the contents, and the stretches waiting for the encoder as (content, stretch) places.
#[derive(Default)]
struct Load {
    items: Vec<Item>,
    queue: VecDeque<(usize, usize)>,
}

impl Load {
    /// Whether a content that is still being worked on came from a file a person just changed.
    fn is_fresh(&self) -> bool {
        self.items.iter().any(|i| !i.done && i.fresh)
    }

    fn finished(&self) -> bool {
        self.items.iter().all(|i| i.done)
    }

    /// Whether every content is either committed, refused, or has all its vectors.
    fn all_encoded(&self) -> bool {
        self.items
            .iter()
            .all(|i| i.done || i.failed.is_some() || i.remaining == 0)
    }

    /// The encoder refused stretch `place` of content `index`, and it is a description: only it goes, the content and its
    /// other stretches stay and are paid as before. The caller has already told the index (`refuse_description`).
    fn skip(&mut self, index: usize, place: usize) {
        let item = &mut self.items[index];
        item.skipped[place] = true;
        item.tokens[place] = None;
        item.remaining = item.remaining.saturating_sub(1);
        self.queue.retain(|&(c, p)| !(c == index && p == place));
    }

    fn fail(&mut self, index: usize, why: String) {
        let item = &mut self.items[index];
        item.failed = Some(why);
        item.remaining = 0;
        item.tokens.iter_mut().for_each(|t| *t = None);
        self.queue.retain(|&(c, _)| c != index);
    }
}

impl<S: EncoderSource, H: Host> Indexer<S, H> {
    /// Encodes what is owed and commits the vectors, until nothing is left that this run may pay, or something has to be
    /// given way to. `fresh_only`: only the contents of files a person just changed (backfill is off).
    pub(crate) fn meaning_stage(&mut self, fresh_only: bool) -> Result<Meaning> {
        let mut load = Load::default();
        let began = self.host.now();
        self.last_commit = began;
        let mut paid = 0u64;
        let mut announced = false;
        loop {
            if let Some(end) = self.meaning_interrupted(began, load.is_fresh())? {
                // The stage ends here: the last payment says an exact count of what still waits.
                self.waiting_seen = None;
                self.pay(&mut load, &mut paid)?;
                return Ok(end);
            }
            if load.finished() {
                load = Load::default();
                if !self.load_more(&mut load, fresh_only)? {
                    if announced {
                        self.say_meaning("done", paid)?;
                    }
                    return Ok(Meaning::Done);
                }
                if !announced {
                    announced = true;
                    self.say_meaning("started", paid)?;
                }
            }
            let work = match load
                .queue
                .front()
                .map(|&(c, _)| load.items[c].fresh || self.all_fresh)
            {
                Some(true) => Work::Fresh,
                _ => Work::Backlog,
            };
            match self.ask_stage(work, Stage::Meaning, None)? {
                Asked::Go { tokens, threads } => {
                    self.encode_step(&mut load, tokens, threads)?;
                    let late = self.host.now().saturating_sub(self.last_commit)
                        >= self.settings.commit_every;
                    if load.all_encoded() || late {
                        self.pay(&mut load, &mut paid)?;
                    }
                }
                Asked::Restart(finish) => {
                    self.finish_open(&mut load, finish)?;
                    self.pay(&mut load, &mut paid)?;
                    return Ok(Meaning::End(RunEnd::Restart));
                }
                Asked::End(end) => {
                    self.pay(&mut load, &mut paid)?;
                    return Ok(Meaning::End(end));
                }
            }
        }
    }

    /// What the stage gives way to between two batches: a stop, a sync, a file waiting to be read, fresh work on the other
    /// index.
    fn meaning_interrupted(&mut self, began: Duration, on_fresh: bool) -> Result<Option<Meaning>> {
        if self.shared.stop.is_stopped() {
            return Ok(Some(Meaning::End(RunEnd::Stopped)));
        }
        // As in the words stage, a sync waits until the stage has had a little time (a sync that the run itself asked for
        // is made once the run is over).
        if self.shared.sync.load(Ordering::SeqCst)
            && self.host.now().saturating_sub(began) >= Duration::from_secs(2)
        {
            return Ok(Some(Meaning::End(RunEnd::SyncWanted)));
        }
        if self.words_runnable()? {
            return Ok(Some(Meaning::MoreWords));
        }
        // Fresh work on the other index goes before this one's backlog, but never before this one's own fresh work (two
        // indexes that each give way to the other's would go back and forth for ever).
        let own_fresh = on_fresh || self.all_fresh || !self.meaning_fresh.list.is_empty();
        if !own_fresh && self.other_has_fresh()? {
            return Ok(Some(Meaning::End(RunEnd::SyncWanted)));
        }
        Ok(None)
    }

    /// Reads the next contents that owe vectors back from the index: those of fresh files first, then (unless
    /// `fresh_only`) the rest. False when there are none.
    fn load_more(&mut self, load: &mut Load, fresh_only: bool) -> Result<bool> {
        let mut owed: Vec<Owed> = Vec::new();
        let mut fresh = false;
        let stretches = self
            .settings
            .commit_stretches
            .clamp(1, store::MAX_BATCH_STRETCHES);
        while owed.is_empty() && !self.meaning_fresh.list.is_empty() {
            let mut ids = Vec::new();
            while ids.len() < MEANING_CONTENTS
                && let Some(id) = self.meaning_fresh.list.pop_front()
            {
                self.meaning_fresh.set.remove(&id);
                ids.push(id);
            }
            let (found, looked) = self.writer.owed_among(&ids, stretches)?;
            // What the cap left out waits at the front of the line, still fresh.
            for &id in ids[looked..].iter().rev() {
                self.meaning_fresh.set.insert(id);
                self.meaning_fresh.list.push_front(id);
            }
            owed = found;
            fresh = true;
        }
        if owed.is_empty() && !fresh_only {
            owed = self.writer.owed_contents(MEANING_CONTENTS, stretches)?;
            fresh = false;
        }
        for o in owed {
            let index = load.items.len();
            // A PDF's page is stored whole, for keywords, and encoded as its first 4,000 characters, as Swift does
            // (`text.prefix(4000)`). The cut is made here and not where the page is read, because what the encoder is
            // given is made from what the index holds, after any restart.
            let pdf = o.variant.starts_with(crate::stretch::PDF_VARIANT_PREFIX);
            let prompts: Vec<String> = o
                .stretches
                .iter()
                .map(|s| {
                    let text = if pdf {
                        engine::swift::prefix(&s.text, crate::stretch::PDF_PROMPT_CHARS)
                    } else {
                        &s.text
                    };
                    query::prompts::document(o.title.as_deref(), text)
                })
                .collect();
            for p in 0..prompts.len() {
                load.queue.push_back((index, p));
            }
            load.items.push(Item {
                content: o.content,
                fresh,
                ids: o.stretches.iter().map(|s| s.id).collect(),
                description: o.stretches.iter().map(|s| s.description).collect(),
                skipped: vec![false; o.stretches.len()],
                remaining: prompts.len(),
                tokens: vec![None; prompts.len()],
                vectors: vec![None; prompts.len()],
                prompts,
                started: false,
                failed: None,
                done: false,
            });
        }
        Ok(!load.items.is_empty())
    }

    /// One batch: stretches from the front of the queue, packed up to `max_tokens` (a longer one alone, and at most the
    /// encoder's number of texts), run once.
    fn encode_step(&mut self, load: &mut Load, max_tokens: u32, threads: u32) -> Result<()> {
        self.ensure_encoder(threads)?;
        let Some(encoder) = self.encoder.as_mut() else {
            return Err(Error::Encoder("the encoder isn't loaded".into()));
        };
        let cap = encoder.max_texts().max(1);
        let mut picked: Vec<(usize, usize)> = Vec::new();
        let mut sum = 0usize;
        while let Some(&(c, p)) = load.queue.front() {
            if load.items[c].failed.is_some() {
                load.queue.pop_front();
                continue;
            }
            // Tokenised once: the count packs the batch, and the tokens themselves go to the encoder.
            let item = &mut load.items[c];
            let n = match &item.tokens[p] {
                Some(tokens) => tokens.len(),
                None => match encoder.tokenize(&item.prompts[p]) {
                    Ok(tokens) => {
                        let n = tokens.len();
                        item.tokens[p] = Some(tokens);
                        n
                    }
                    Err(e) => {
                        load.queue.pop_front();
                        if item.description[p] {
                            self.writer.refuse_description(item.content)?;
                            load.skip(c, p);
                        } else {
                            load.fail(c, format!("the encoder refused a stretch: {}", e.message));
                        }
                        continue;
                    }
                },
            };
            if !picked.is_empty() && (picked.len() >= cap || sum + n > max_tokens as usize) {
                break;
            }
            load.queue.pop_front();
            picked.push((c, p));
            sum += n;
            if n > max_tokens as usize {
                break;
            }
        }
        if picked.is_empty() {
            return Ok(());
        }
        let mut batch: Vec<Prepared<'_>> = Vec::with_capacity(picked.len());
        for &(c, p) in &picked {
            let item = &load.items[c];
            let Some(tokens) = item.tokens[p].as_deref() else {
                return Err(Error::Encoder("a stretch to encode has no tokens".into()));
            };
            batch.push(Prepared {
                text: &item.prompts[p],
                tokens,
            });
        }
        let began = self.host.now();
        let result = encoder.embed_tokens(&batch);
        drop(batch);
        match result {
            Ok(done) => {
                if done.vectors.len() != picked.len() {
                    return Err(Error::Encoder(format!(
                        "{} vectors came back for {} texts",
                        done.vectors.len(),
                        picked.len()
                    )));
                }
                for ((c, p), vector) in picked.iter().zip(done.vectors) {
                    let item = &mut load.items[*c];
                    item.vectors[*p] = Some(vector);
                    item.tokens[*p] = None;
                    item.remaining = item.remaining.saturating_sub(1);
                    item.started = true;
                }
                self.stats.batches += 1;
                self.stats.encoded += picked.len();
                self.stats.tokens += done.tokens;
                self.stats.busy += done.process_time;
                let now = self.host.now();
                let readings = self
                    .host
                    .readings(self.settings.limits.quiet_when_person_active);
                self.governor.after_batch(
                    BatchCost {
                        wall: now.saturating_sub(began),
                        process_time: done.process_time,
                        tokens: u32::try_from(done.tokens).unwrap_or(u32::MAX),
                    },
                    &readings,
                    now,
                );
                Ok(())
            }
            Err(failure) => match failure.text.and_then(|i| picked.get(i).copied()) {
                Some((c, p)) if load.items[c].description[p] => {
                    // A description was refused (a vector of zeros, say): only it goes, with a mark in its place, and
                    // its document keeps its words and vectors. The rest of the batch goes back to the queue.
                    self.writer.refuse_description(load.items[c].content)?;
                    for item in picked.into_iter().rev() {
                        if item != (c, p) {
                            load.queue.push_front(item);
                        }
                    }
                    load.skip(c, p);
                    Ok(())
                }
                Some((c, _)) => {
                    // One stretch was refused (a vector of zeros, say): its content is given up with the reason, and
                    // the other stretches of the batch go back to the front of the queue.
                    for item in picked.into_iter().rev() {
                        if item.0 != c {
                            load.queue.push_front(item);
                        }
                    }
                    load.fail(
                        c,
                        format!("the encoder refused a stretch: {}", failure.message),
                    );
                    Ok(())
                }
                None => Err(Error::Encoder(failure.message)),
            },
        }
    }

    /// The stretches of the contents the encoder has started on, in batches of at most `tokens`, no resting.
    fn finish_open(&mut self, load: &mut Load, tokens: u32) -> Result<()> {
        let open: std::collections::HashSet<usize> = load
            .items
            .iter()
            .enumerate()
            .filter(|(_, i)| i.started && i.remaining > 0 && i.failed.is_none() && !i.done)
            .map(|(n, _)| n)
            .collect();
        if open.is_empty() {
            return Ok(());
        }
        let (mine, rest): (VecDeque<_>, VecDeque<_>) =
            load.queue.drain(..).partition(|(c, _)| open.contains(c));
        load.queue = mine;
        let threads = self.settings.limits.threads;
        while !load.queue.is_empty() {
            self.encode_step(load, tokens.max(governor::MIN_BATCH_TOKENS), threads)?;
        }
        load.queue = rest;
        Ok(())
    }

    /// The vectors of every content that is whole go to the index in one transaction, and the contents the encoder
    /// refused are given up; the rest stays loaded.
    fn pay(&mut self, load: &mut Load, paid: &mut u64) -> Result<()> {
        let mut vectors: Vec<NewVectors> = Vec::new();
        let mut paying: Vec<usize> = Vec::new();
        let mut refused: Vec<(usize, String)> = Vec::new();
        for (n, item) in load.items.iter_mut().enumerate() {
            if item.done {
                continue;
            }
            if let Some(why) = &item.failed {
                refused.push((n, why.clone()));
            } else if item.remaining == 0 {
                let mut list = Vec::with_capacity(item.ids.len());
                let skipped = std::mem::take(&mut item.skipped);
                for (at, (id, v)) in item
                    .ids
                    .iter()
                    .zip(std::mem::take(&mut item.vectors))
                    .enumerate()
                {
                    if skipped.get(at) == Some(&true) {
                        continue;
                    }
                    let Some(v) = v else {
                        return Err(Error::Encoder("a stretch has no vector".into()));
                    };
                    list.push((*id, v));
                }
                // A content whose only owed stretch was a refused description has nothing to pay.
                if !list.is_empty() {
                    vectors.push(NewVectors {
                        content: item.content,
                        vectors: list,
                    });
                }
                paying.push(n);
            }
        }
        if vectors.is_empty() && refused.is_empty() {
            self.last_commit = self.host.now();
            return Ok(());
        }
        let mut committed = 0usize;
        if !vectors.is_empty() {
            (self.settings.before_vectors)(&mut self.writer);
            let report = self.write_vectors(&vectors)?;
            committed = report.contents_paid;
            self.stats.commits += 1;
        }
        for (n, why) in &refused {
            // As before, a content the encoder refuses fails its files and is not kept. They were counted as finished
            // when their words were committed; the event says what became of them.
            for path in self.writer.give_up_vectors(load.items[*n].content, why)? {
                self.say(
                    "meaning",
                    json!({"state": "failed", "path": path, "note": why, "code": self.side.is_code()}),
                );
            }
        }
        self.last_commit = self.host.now();
        for n in paying.into_iter().chain(refused.iter().map(|(n, _)| *n)) {
            load.items[n].done = true;
            load.items[n].vectors = Vec::new();
            load.items[n].prompts = Vec::new();
            load.items[n].tokens = Vec::new();
        }
        // The governor counts finished files to tell a restart that makes progress from one that doesn't.
        for _ in 0..committed {
            self.governor.file_finished();
        }
        self.stats.paid += committed;
        *paid += committed as u64;
        self.say_meaning("progress", *paid)
    }

    /// Says how far the meaning stage is: contents paid in this run, and contents that still owe their vectors.
    /// The count of contents still waiting is exact when a stage starts, ends or is interrupted, and at most every
    /// `WAITING_EVERY` in between, where it is the last exact count less what was paid since (counting reads every
    /// debt: after every payment it would make the stage quadratic in the backlog).
    fn say_meaning(&mut self, state: &str, paid: u64) -> Result<()> {
        let now = self.host.now();
        let waiting = match self.waiting_seen {
            Some((at, count, paid_then))
                if state == "progress" && now.saturating_sub(at) < WAITING_EVERY =>
            {
                count.saturating_sub(paid.saturating_sub(paid_then))
            }
            _ => {
                let count = self.writer.owed_count()?;
                self.waiting_seen = Some((now, count, paid));
                count
            }
        };
        self.say(
            "meaning",
            json!({"state": state, "done": paid, "waiting": waiting, "code": self.side.is_code()}),
        );
        Ok(())
    }
}
