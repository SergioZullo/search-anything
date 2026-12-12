//! Raw llama.cpp knobs for the Apple-silicon report (docs/BASELINE.md, "Apple silicon, 2026-12-12"). A measurement
//! tool and nothing else: it opens the model with its own settings, through `llama_sys` directly, because the crate's
//! `TextEncoder` fixes the context size, the micro-batch, flash attention, the KV types and the way weights are loaded.
//! The app never runs it.
//!
//! ```text
//! mseries_probe run --model <gguf> --prompts <json array of the texts> [options]
//!     --ctx N        context, and so the largest batch (default 2048)       --ubatch N   micro-batch (default: ctx)
//!     --seqs N       texts in a batch, n_seq_max (default 16)               --cap N      most tokens packed into a batch (default 2048)
//!     --max-text N   a text is cut to this many tokens (default 2048)       --device metal|processor
//!     --flash auto|on|off   --kv f16|q8_0|f32|bf16|q4_0   --load auto|none|mmap|mlock|direct   --threads N
//!     --no-op-offload  --no-offload-kqv   --reps N (passes over the texts in one load; default 1)
//!     --out <file>   the vectors of the last pass: per text, its FNV-1a hash (u64) and 768 f32
//! mseries_probe cmp <a> <b>      cosines of the vectors two `--out` files hold for the same text
//! ```
//!
//! Prints one JSON line. Vectors, batches and tokens are as the indexer makes them (`<bos> text <eos>`, mean pooling,
//! one sequence per text), but the batch is packed by a fixed cap, not by the governor.
#![allow(clippy::too_many_lines)]

use llama_sys as sys;
use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::{CString, c_char, c_void};
use std::ptr::NonNull;
use std::time::Instant;

#[path = "../tests/common/footprint.rs"]
mod footprint;

const DIM: usize = 768;

/// Seconds the call took, and one vector per text.
type Timed = (f64, Vec<Vec<f32>>);

/// Everything that goes to stderr from llama.cpp is kept, so the log can be read for what was chosen.
unsafe extern "C" fn log_to_stderr(
    _level: sys::ggml_log_level,
    text: *const c_char,
    _user: *mut c_void,
) {
    if text.is_null() {
        return;
    }
    // SAFETY: llama.cpp passes a NUL-terminated string valid for the length of this call; it is copied at once.
    let text = unsafe { std::ffi::CStr::from_ptr(text) }.to_string_lossy();
    eprint!("{text}");
}

struct Rig {
    model: NonNull<sys::llama_model>,
    ctx: NonNull<sys::llama_context>,
    batch: NonNull<sys::llama_batch_ext>,
    vocab: *const sys::llama_vocab,
    eos: i32,
}

impl Drop for Rig {
    fn drop(&mut self) {
        // SAFETY: each handle is freed once, here, in the order llama.cpp needs: batch, context, model. Nothing else
        // holds them.
        unsafe {
            sys::llama_batch_ext_free(self.batch.as_ptr());
            sys::llama_free(self.ctx.as_ptr());
            sys::llama_model_free(self.model.as_ptr());
        }
    }
}

struct Cfg {
    model: String,
    ctx: u32,
    ubatch: Option<u32>,
    seqs: u32,
    cap: usize,
    max_text: usize,
    processor: bool,
    flash: i32,
    kv: u32,
    load: Option<i32>,
    threads: Option<i32>,
    op_offload: bool,
    offload_kqv: bool,
}

fn kv_type(name: &str) -> Result<u32, String> {
    Ok(match name {
        "f16" => sys::ggml_type_GGML_TYPE_F16,
        "f32" => sys::ggml_type_GGML_TYPE_F32,
        "bf16" => sys::ggml_type_GGML_TYPE_BF16,
        "q8_0" => sys::ggml_type_GGML_TYPE_Q8_0,
        "q4_0" => sys::ggml_type_GGML_TYPE_Q4_0,
        other => return Err(format!("--kv is f16, f32, bf16, q8_0 or q4_0, not {other}")),
    } as u32)
}

impl Rig {
    fn open(cfg: &Cfg) -> Result<Rig, Box<dyn Error>> {
        // SAFETY: the log callback has the signature llama.cpp wants and lives for the whole program; the backend is
        // initialised once, before anything else, in this single-threaded tool.
        unsafe {
            sys::llama_log_set(Some(log_to_stderr), std::ptr::null_mut());
            sys::llama_backend_init();
        }
        let path = CString::new(cfg.model.clone())?;
        // SAFETY: returns a plain struct by value.
        let mut mp = unsafe { sys::llama_model_default_params() };
        let mut devices: [sys::ggml_backend_dev_t; 2] = [std::ptr::null_mut(); 2];
        if cfg.processor {
            mp.n_gpu_layers = 0;
            // SAFETY: needs only the backend initialised above; NULL when there is no such device.
            let cpu = unsafe {
                sys::ggml_backend_dev_by_type(
                    sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_CPU,
                )
            };
            if cpu.is_null() {
                return Err("no processor device".into());
            }
            devices[0] = cpu;
            mp.devices = devices.as_mut_ptr();
        } else {
            mp.n_gpu_layers = 999;
        }
        if let Some(mode) = cfg.load {
            mp.load_mode = mode as _;
        }
        // SAFETY: `path` is a NUL-terminated path that outlives the call; `mp` came from the default-params function
        // and its `devices` is NULL or points into `devices`, which lives past this call.
        let raw = unsafe { sys::llama_model_load_from_file(path.as_ptr(), mp) };
        let model = NonNull::new(raw).ok_or("the model did not load")?;
        // SAFETY: `model` is the live model just made.
        let vocab = unsafe { sys::llama_model_get_vocab(model.as_ptr()) };
        // SAFETY: returns a plain struct by value.
        let mut cp = unsafe { sys::llama_context_default_params() };
        cp.n_ctx = cfg.ctx;
        cp.n_batch = cfg.ctx;
        cp.n_ubatch = cfg.ubatch.unwrap_or(cfg.ctx);
        cp.n_seq_max = cfg.seqs;
        cp.kv_unified = true;
        cp.embeddings = true;
        cp.pooling_type = sys::llama_pooling_type::LLAMA_POOLING_TYPE_MEAN;
        cp.op_offload = cfg.op_offload && !cfg.processor;
        cp.offload_kqv = cfg.offload_kqv && !cfg.processor;
        cp.flash_attn_type = cfg.flash as _;
        cp.type_k = cfg.kv as _;
        cp.type_v = cfg.kv as _;
        if let Some(t) = cfg.threads {
            cp.n_threads = t;
            cp.n_threads_batch = t;
        }
        // SAFETY: `model` is live; `cp` came from the default-params function and holds only plain values.
        let raw = unsafe { sys::llama_init_from_model(model.as_ptr(), cp) };
        let Some(ctx) = NonNull::new(raw) else {
            // SAFETY: the model was just made and nothing else holds it.
            unsafe { sys::llama_model_free(model.as_ptr()) };
            return Err("the context did not open (its log says why)".into());
        };
        // SAFETY: `ctx` is live.
        let raw = unsafe { sys::llama_batch_ext_init(ctx.as_ptr()) };
        let Some(batch) = NonNull::new(raw) else {
            // SAFETY: both were just made and nothing else holds them.
            unsafe {
                sys::llama_free(ctx.as_ptr());
                sys::llama_model_free(model.as_ptr());
            }
            return Err("the batch did not open".into());
        };
        // SAFETY: `vocab` belongs to the live model.
        let eos = unsafe { sys::llama_vocab_eos(vocab) };
        Ok(Rig {
            model,
            ctx,
            batch,
            vocab,
            eos,
        })
    }

    fn n_ctx_train(&self) -> i32 {
        // SAFETY: the model is live.
        unsafe { sys::llama_model_n_ctx_train(self.model.as_ptr()) }
    }

    /// `<bos> text <eos>`, cut to `max` tokens as the app cuts (the first `max - 1` and the end token).
    fn tokenize(&self, text: &str, max: usize) -> Result<Vec<i32>, Box<dyn Error>> {
        let len = i32::try_from(text.len())?;
        let mut buf = vec![0i32; text.len() + 8];
        let call = |buf: &mut Vec<i32>| {
            // SAFETY: the text pointer and `len` describe the live `&str`; `buf` has `buf.len()` writable slots, which
            // is the maximum passed; the vocabulary is live.
            unsafe {
                sys::llama_tokenize(
                    self.vocab,
                    text.as_ptr().cast::<c_char>(),
                    len,
                    buf.as_mut_ptr(),
                    i32::try_from(buf.len()).unwrap_or(i32::MAX),
                    true,
                    true,
                )
            }
        };
        let mut n = call(&mut buf);
        if n < 0 {
            buf = vec![0i32; usize::try_from(-n)?];
            n = call(&mut buf);
        }
        buf.truncate(usize::try_from(n).map_err(|_| "tokenising failed")?);
        if buf.len() > max {
            buf.truncate(max - 1);
            buf.push(self.eos);
        }
        Ok(buf)
    }

    /// One batch of whole texts: returns (process seconds, vectors).
    fn run(&mut self, texts: &[&[i32]]) -> Result<Timed, Box<dyn Error>> {
        // SAFETY: the batch is live and exclusively held.
        unsafe { sys::llama_batch_ext_clear(self.batch.as_ptr()) };
        for (seq, tokens) in texts.iter().enumerate() {
            for (pos, &token) in tokens.iter().enumerate() {
                // SAFETY: the batch is live; a full batch or a bad sequence returns a negative index, checked below.
                let at = unsafe {
                    sys::llama_batch_ext_add_token(self.batch.as_ptr(), i32::try_from(seq)?, token)
                };
                if at < 0 {
                    return Err("the batch is full".into());
                }
                let positions: [sys::llama_pos; 4] = [i32::try_from(pos)?, 0, 0, 0];
                // SAFETY: `at` came from `add_token` on this batch; `positions` is four readable i32, copied during
                // the call.
                let placed = unsafe {
                    sys::llama_batch_ext_set_pos(self.batch.as_ptr(), at, positions.as_ptr())
                };
                // SAFETY: the same batch and index.
                let output =
                    unsafe { sys::llama_batch_ext_set_output_embd(self.batch.as_ptr(), at, true) };
                if !(placed && output) {
                    return Err("a token could not be placed".into());
                }
            }
        }
        let began = Instant::now();
        // SAFETY: the context and batch are live; one thread owns them.
        let status = unsafe {
            sys::llama_process(
                self.ctx.as_ptr(),
                sys::llama_process_type::LLAMA_PROCESS_TYPE_ENCODE,
                self.batch.as_ptr(),
            )
        };
        if status != 0 {
            return Err(format!("llama_process said {status}").into());
        }
        let mut out = Vec::with_capacity(texts.len());
        for seq in 0..texts.len() {
            // SAFETY: the context is live; an unknown sequence gives NULL.
            let row =
                unsafe { sys::llama_get_embeddings_seq(self.ctx.as_ptr(), i32::try_from(seq)?) };
            if row.is_null() {
                return Err("a sequence has no output".into());
            }
            // SAFETY: with mean pooling llama.cpp owns DIM floats at `row`, valid until the next `llama_process`;
            // they are copied before then.
            out.push(unsafe { std::slice::from_raw_parts(row, DIM) }.to_vec());
        }
        Ok((began.elapsed().as_secs_f64(), out))
    }
}

fn fnv(text: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

fn read_dump(path: &str) -> Result<BTreeMap<u64, Vec<f32>>, Box<dyn Error>> {
    let bytes = std::fs::read(path)?;
    let mut out = BTreeMap::new();
    for rec in bytes.as_chunks::<{ 8 + DIM * 4 }>().0 {
        let key = u64::from_le_bytes(rec[..8].try_into()?);
        let v: Vec<f32> = rec[8..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();
        out.insert(key, v);
    }
    Ok(out)
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let (mut dot, mut na, mut nb) = (0f64, 0f64, 0f64);
    for (x, y) in a.iter().zip(b) {
        dot += f64::from(*x) * f64::from(*y);
        na += f64::from(*x) * f64::from(*x);
        nb += f64::from(*y) * f64::from(*y);
    }
    dot / (na.sqrt() * nb.sqrt())
}

fn cmp(a: &str, b: &str) -> Result<(), Box<dyn Error>> {
    let (va, vb) = (read_dump(a)?, read_dump(b)?);
    let mut all: Vec<f64> = va
        .iter()
        .filter_map(|(k, x)| vb.get(k).map(|y| cosine(x, y)))
        .collect();
    if all.is_empty() {
        return Err("no text in common".into());
    }
    all.sort_by(|x, y| x.total_cmp(y));
    let pick = |p: f64| all[((all.len() as f64 - 1.0) * p).round() as usize];
    println!(
        "{}",
        serde_json::json!({"compared": all.len(), "only_a": va.len() - all.len(), "only_b": vb.len() - all.len(),
            "min": pick(0.0), "p01": pick(0.01), "median": pick(0.5), "max": pick(1.0)})
    );
    Ok(())
}

fn run(args: &[String]) -> Result<(), Box<dyn Error>> {
    let get = |key: &str| {
        args.iter()
            .position(|a| a == key)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let has = |key: &str| args.iter().any(|a| a == key);
    let ctx: u32 = get("--ctx").map(|v| v.parse()).transpose()?.unwrap_or(2048);
    let cfg = Cfg {
        model: get("--model").ok_or("--model is needed")?,
        ctx,
        ubatch: get("--ubatch").map(|v| v.parse()).transpose()?,
        seqs: get("--seqs").map(|v| v.parse()).transpose()?.unwrap_or(16),
        cap: get("--cap").map(|v| v.parse()).transpose()?.unwrap_or(2048),
        max_text: get("--max-text")
            .map(|v| v.parse())
            .transpose()?
            .unwrap_or(2048),
        processor: get("--device").is_some_and(|d| d == "processor"),
        flash: match get("--flash").as_deref() {
            None | Some("auto") => -1,
            Some("on") => 1,
            Some("off") => 0,
            Some(other) => return Err(format!("--flash is auto, on or off, not {other}").into()),
        },
        kv: kv_type(&get("--kv").unwrap_or_else(|| "f16".into()))?,
        load: match get("--load").as_deref() {
            None => None,
            Some("auto") => Some(-1),
            Some("none") => Some(0),
            Some("mmap") => Some(1),
            Some("mlock") => Some(2),
            Some("direct") => Some(4),
            Some(other) => {
                return Err(
                    format!("--load is auto, none, mmap, mlock or direct, not {other}").into(),
                );
            }
        },
        threads: get("--threads").map(|v| v.parse()).transpose()?,
        op_offload: !has("--no-op-offload"),
        offload_kqv: !has("--no-offload-kqv"),
    };
    let reps: usize = get("--reps").map(|v| v.parse()).transpose()?.unwrap_or(1);
    let prompts: Vec<String> = serde_json::from_str(&std::fs::read_to_string(
        get("--prompts").ok_or("--prompts is needed")?,
    )?)?;
    let opened = Instant::now();
    let mut rig = Rig::open(&cfg)?;
    let open_s = opened.elapsed().as_secs_f64();
    let after_open = footprint::current();
    let mut peak = after_open.unwrap_or(0);
    // Tokenised once, timed: the processor's share of the work that is not in the model.
    let began = Instant::now();
    let mut tokens: Vec<Vec<i32>> = Vec::with_capacity(prompts.len());
    for p in &prompts {
        tokens.push(rig.tokenize(p, cfg.max_text)?);
    }
    let tokenise_s = began.elapsed().as_secs_f64();
    // Warm-up, as the encoder does: twice on a short text.
    let warm = rig.tokenize("task: search result | query: warm up", cfg.max_text)?;
    for _ in 0..2 {
        rig.run(&[&warm])?;
    }
    // Packed in order: until the next text would pass the cap or the sequence limit; a text longer than the cap alone.
    let mut plan: Vec<std::ops::Range<usize>> = Vec::new();
    let mut start = 0;
    while start < tokens.len() {
        let (mut end, mut sum) = (start, 0usize);
        while end < tokens.len() {
            let n = tokens[end].len();
            if end > start && (end - start >= cfg.seqs as usize || sum + n > cfg.cap) {
                break;
            }
            sum += n;
            end += 1;
            if n > cfg.cap {
                break;
            }
        }
        plan.push(start..end);
        start = end;
    }
    let mut passes = Vec::new();
    let mut last: Vec<Vec<f32>> = Vec::new();
    // (tokens in batch, process seconds) of every batch of every pass, for the cost per token by batch size.
    let mut points: Vec<(usize, f64)> = Vec::new();
    for _ in 0..reps {
        let mut process = 0.0;
        let mut vectors: Vec<Vec<f32>> = Vec::with_capacity(tokens.len());
        let pass = Instant::now();
        for range in &plan {
            let texts: Vec<&[i32]> = tokens[range.clone()].iter().map(Vec::as_slice).collect();
            let sum: usize = texts.iter().map(|t| t.len()).sum();
            let (secs, v) = rig.run(&texts)?;
            process += secs;
            points.push((sum, secs));
            vectors.extend(v);
            if let Some(b) = footprint::current() {
                peak = peak.max(b);
            }
        }
        passes.push((process, pass.elapsed().as_secs_f64()));
        last = vectors;
    }
    let total_tokens: usize = tokens.iter().map(Vec::len).sum();
    let best = passes.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    // Cost per token by batch size: buckets of the batch's token count.
    let mut buckets: BTreeMap<usize, (f64, usize, usize)> = BTreeMap::new();
    for (n, secs) in &points {
        let key = (n / 512 + 1) * 512;
        let e = buckets.entry(key).or_insert((0.0, 0, 0));
        e.0 += secs;
        e.1 += n;
        e.2 += 1;
    }
    let by_size: Vec<serde_json::Value> = buckets
        .iter()
        .map(|(k, (secs, n, count))| {
            serde_json::json!({"up_to_tokens": k, "batches": count, "us_per_token": secs / *n as f64 * 1e6})
        })
        .collect();
    if let Some(out) = get("--out") {
        let mut bytes = Vec::with_capacity(prompts.len() * (8 + DIM * 4));
        for (p, v) in prompts.iter().zip(&last) {
            bytes.extend_from_slice(&fnv(p).to_le_bytes());
            for x in v {
                bytes.extend_from_slice(&x.to_le_bytes());
            }
        }
        std::fs::write(out, bytes)?;
    }
    println!(
        "{}",
        serde_json::json!({
            "ctx": cfg.ctx, "ubatch": cfg.ubatch.unwrap_or(cfg.ctx), "seqs": cfg.seqs, "cap": cfg.cap,
            "device": if cfg.processor { "processor" } else { "metal" },
            "flash": cfg.flash, "kv": get("--kv").unwrap_or_else(|| "f16".into()), "load": get("--load"),
            "threads": cfg.threads, "n_ctx_train": rig.n_ctx_train(),
            "open_s": open_s, "footprint_after_open_mb": after_open.map(|b| b as f64 / 1e6),
            "peak_footprint_mb": peak as f64 / 1e6,
            "texts": tokens.len(), "tokens": total_tokens, "batches": plan.len(),
            "tokens_per_batch": total_tokens as f64 / plan.len().max(1) as f64,
            "texts_per_batch": tokens.len() as f64 / plan.len().max(1) as f64,
            "tokenise_s": tokenise_s,
            "pass_process_s": passes.iter().map(|p| p.0).collect::<Vec<_>>(),
            "pass_wall_s": passes.iter().map(|p| p.1).collect::<Vec<_>>(),
            "tokens_per_s_best": total_tokens as f64 / best,
            "by_batch_size": by_size,
        })
    );
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("run") => run(&args[1..]),
        Some("cmp") => match args.as_slice() {
            [_, a, b] => cmp(a, b),
            _ => Err("mseries_probe cmp <a> <b>".into()),
        },
        _ => Err("mseries_probe run|cmp ... (see the top of the file)".into()),
    }
}
