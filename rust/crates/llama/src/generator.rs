//! The generator: a chat model that writes a short text from a system text and a user text, in steps a caller can
//! measure, rest between and stop.
//!
//! Everything about what llama.cpp may abort on is closed here before the call: sizes, token numbers, threads, the
//! batch. The token is chosen in Rust from the scores (greedy, with a repeat penalty), so none of llama.cpp's samplers
//! (and none of its C++ exceptions) is on the path. The list of what was found by reading its source is in the crate
//! documentation (`lib.rs`).
use crate::encoder::{Device, MAX_THREADS};
use crate::error::Error;
use crate::ffi::{Decoded, GenConfig, GenContext, Model};
use crate::gen_plan::{
    LoopGuard, MAX_BATCH_TOKENS, MAX_BYTES_PER_TOKEN, MAX_CONTEXT_TOKENS, MAX_OUTPUT_TOKENS,
    MAX_STOP_BYTES, MAX_STOP_STRINGS, MAX_SYSTEM_BYTES, MAX_TEXT_BYTES, MIN_USER_TOKENS, Overflow,
    answer_is_full, chat, cut_middle, cut_text_middle, pick, prompt_budget,
};
use crate::gen_text::{Cut, Filter};
use std::num::NonZeroU32;
use std::path::Path;
use std::time::{Duration, Instant};

/// How many of the last tokens of an answer the repeat penalty looks at.
const PENALTY_WINDOW: usize = 64;

/// The spellings that end an answer whatever the request says, see [`Request::stop`].
const THINKING_TAGS: [&str; 2] = ["<think>", "</think>"];

/// What stands where the middle of a long text was left out.
const CUT_MARKER: &str = "\n[...]\n";

/// How a [`Generator`] is opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratorOptions {
    /// Tokens the context holds: the prompt and the answer together. A multiple of 256 (llama.cpp rounds up to one, and
    /// what is counted must be what exists), at most [`MAX_CONTEXT_TOKENS`] and at most what the model was trained
    /// for. The memory of the context grows with it. Default 2048.
    pub context_tokens: u32,
    /// Most tokens llama.cpp is given in one call, from 1 to the context and to [`MAX_BATCH_TOKENS`]. The compute
    /// buffers grow with it. Default 512.
    pub batch_tokens: u32,
    /// Where the model runs. Default [`Device::Metal`].
    pub device: Device,
    /// Threads for the processor's share of the work. Default `None`: llama.cpp's own number. Can be changed later with
    /// [`Generator::set_threads`].
    pub threads: Option<NonZeroU32>,
}

impl Default for GeneratorOptions {
    fn default() -> Self {
        GeneratorOptions {
            context_tokens: 2048,
            batch_tokens: 512,
            device: Device::Metal,
            threads: None,
        }
    }
}

fn check_threads(threads: NonZeroU32) -> Result<i32, Error> {
    if threads.get() > MAX_THREADS {
        return Err(Error::InvalidOptions(
            "threads must be at most MAX_THREADS (512)",
        ));
    }
    // At most 512, so it fits.
    Ok(threads.get() as i32)
}

impl GeneratorOptions {
    fn validate(&self) -> Result<(), Error> {
        if self.context_tokens == 0 || !self.context_tokens.is_multiple_of(256) {
            return Err(Error::InvalidOptions(
                "context_tokens must be a multiple of 256",
            ));
        }
        if self.context_tokens > MAX_CONTEXT_TOKENS {
            return Err(Error::InvalidOptions(
                "context_tokens must be at most MAX_CONTEXT_TOKENS (16384)",
            ));
        }
        if self.batch_tokens == 0
            || self.batch_tokens > self.context_tokens
            || self.batch_tokens > MAX_BATCH_TOKENS
        {
            return Err(Error::InvalidOptions(
                "batch_tokens must be from 1 to the context and to MAX_BATCH_TOKENS (2048)",
            ));
        }
        if let Some(threads) = self.threads {
            check_threads(threads)?;
        }
        Ok(())
    }
}

/// What to write, and how.
#[derive(Debug, Clone)]
pub struct Request<'a> {
    /// What the model is told it is for. May be empty (then there is no system turn). Written by the program, not by a
    /// person, but special tokens in it are not parsed either. At most [`MAX_SYSTEM_BYTES`].
    pub system: &'a str,
    /// The text to work on. Taken from a person's files: it is data, and a special token spelled in it is plain text.
    pub user: &'a str,
    /// Most tokens of the answer, from 1 to [`MAX_OUTPUT_TOKENS`] and the context. Default 128.
    pub max_tokens: u32,
    /// What happens when the user text does not fit. Default [`Overflow::CutMiddle`].
    pub overflow: Overflow,
    /// The answer ends before the first of these appears. At most [`MAX_STOP_STRINGS`], none empty, none longer than
    /// [`MAX_STOP_BYTES`]. Default none. `<think>` and `</think>` always end an answer, as if they were listed here.
    pub stop: &'a [&'a str],
    /// The answer ends after this many sentences (by a rule of thumb, see `gen_text`). Default none.
    pub max_sentences: Option<NonZeroU32>,
    /// 1.0 is off; above it, a token the answer has already used lately is made less likely, by dividing a positive
    /// score by it. From 1.0 to 2.0. Default 1.0 (a loop is still ended by the loop guard).
    pub repeat_penalty: f32,
    /// Tokens of the prompt per step (one `llama_decode` call, one [`Event::Prompt`]): the unit the governor rests
    /// between. From 1 to the batch size. Default 128.
    pub prompt_chunk: u32,
    /// Tokens of the answer per step (one [`Event::Text`]): the unit of resting and of stopping. From 1 to 64. Default 4.
    pub run_tokens: u32,
}

impl<'a> Request<'a> {
    /// A request with the defaults.
    pub fn new(system: &'a str, user: &'a str) -> Request<'a> {
        Request {
            system,
            user,
            max_tokens: 128,
            overflow: Overflow::CutMiddle,
            stop: &[],
            max_sentences: None,
            repeat_penalty: 1.0,
            prompt_chunk: 128,
            run_tokens: 4,
        }
    }

    fn validate(&self, batch_tokens: usize, context_tokens: usize) -> Result<(), Error> {
        if self.max_tokens == 0 || self.max_tokens > MAX_OUTPUT_TOKENS {
            return Err(Error::InvalidRequest(
                "max_tokens must be from 1 to MAX_OUTPUT_TOKENS (1024)",
            ));
        }
        if self.max_tokens as usize > context_tokens {
            return Err(Error::InvalidRequest("max_tokens must fit in the context"));
        }
        if self.prompt_chunk == 0 || self.prompt_chunk as usize > batch_tokens {
            return Err(Error::InvalidRequest(
                "prompt_chunk must be from 1 to the batch size",
            ));
        }
        if self.run_tokens == 0 || self.run_tokens > 64 {
            return Err(Error::InvalidRequest("run_tokens must be from 1 to 64"));
        }
        if !(1.0..=2.0).contains(&self.repeat_penalty) {
            return Err(Error::InvalidRequest(
                "repeat_penalty must be a number from 1.0 to 2.0",
            ));
        }
        if self.stop.len() > MAX_STOP_STRINGS
            || self
                .stop
                .iter()
                .any(|s| s.is_empty() || s.len() > MAX_STOP_BYTES)
        {
            return Err(Error::InvalidRequest(
                "stop strings: at most 8, none empty, none longer than 64 bytes",
            ));
        }
        if self.max_sentences.is_some_and(|n| n.get() > 16) {
            return Err(Error::InvalidRequest("max_sentences must be at most 16"));
        }
        if self.system.len() > MAX_SYSTEM_BYTES {
            return Err(Error::InvalidRequest(
                "the system text is longer than MAX_SYSTEM_BYTES (16 KiB)",
            ));
        }
        Ok(())
    }
}

/// Why an answer ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishReason {
    /// The model ended its turn.
    EndOfTurn,
    /// [`Request::max_tokens`] tokens were written.
    MaxTokens,
    /// The context had no room for another token (the prompt, which may take half of it, and the answer fill it).
    ContextFull,
    /// One of [`Request::stop`] appeared (or `<think>` or `</think>`, which end every answer); it is not in the text.
    StopString,
    /// [`Request::max_sentences`] sentences were written.
    SentenceLimit,
    /// The caller stopped it.
    Stopped,
    /// The answer began to repeat itself, a block of tokens at least 3 times in a row. The text holds the repeats.
    Loop,
}

/// A finished answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generation {
    /// The answer. Never holds a thinking block: the turn opens with an empty one, the tokens that open one are not
    /// allowed, and the answer ends where it spells `<think>` or `</think>` as text.
    pub text: String,
    /// Why it ended.
    pub finish: FinishReason,
    /// Tokens of the prompt that were read (after any cut).
    pub prompt_tokens: usize,
    /// Tokens left out of the user text, when it did not fit (at least: a text far past the room is first cut by
    /// bytes, counted here at [`MAX_BYTES_PER_TOKEN`] bytes to a token).
    pub prompt_cut_tokens: Option<usize>,
    /// Tokens the model wrote (the end-of-turn token is not counted).
    pub generated_tokens: usize,
    /// Time the model spent on the prompt, the sum of its steps.
    pub prompt_time: Duration,
    /// Time spent choosing and running the answer's tokens, the sum of its steps.
    pub generate_time: Duration,
    /// From the start to the end, resting between steps included.
    pub total_time: Duration,
}

/// A prompt, ready to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    tokens: Vec<i32>,
    cut: Option<usize>,
}

impl Prompt {
    /// The token numbers, the template's words and the two texts.
    pub fn tokens(&self) -> &[i32] {
        &self.tokens
    }

    /// Tokens left out of the user text, when it did not fit.
    pub fn cut_tokens(&self) -> Option<usize> {
        self.cut
    }
}

/// One step of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A piece of the prompt was read: one `llama_decode` call.
    Prompt {
        /// Tokens read so far.
        done: usize,
        /// Tokens in the prompt.
        total: usize,
        /// Tokens in this piece.
        chunk: usize,
        /// How long the piece took, the wait for the GPU included.
        took: Duration,
    },
    /// A run of tokens was written.
    Text {
        /// The text of this run that is final (can be empty: a token may be half a character, or be held back while it
        /// could start a stop string).
        text: String,
        /// Tokens written so far.
        tokens: usize,
        /// How long the run took.
        took: Duration,
    },
    /// The answer is complete. Always the last event.
    Done(Generation),
}

/// What a caller of [`Generator::generate_with`] says after each step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// Go on (after resting, if the hook did).
    Continue,
    /// End the answer here, with [`FinishReason::Stopped`].
    Stop,
}

/// A chat model that writes text. It owns the model and the context, is used by one thread, and is neither `Send` nor
/// `Sync` (it holds raw handles through `NonNull`).
///
/// The context's memory is emptied at the start of every answer (and when a run is dropped), so nothing is kept
/// between calls and nothing grows with their number.
pub struct Generator {
    // Dropped in declaration order: the context, then the model.
    context: GenContext,
    model: Model,
    options: GeneratorOptions,
    /// The model's own template (Jinja source), which the prompt was checked against when it was opened.
    template: String,
    /// Tokens an answer may never contain: controls other than the ends of a turn, and the ones that open or close a
    /// thinking block.
    banned: Vec<i32>,
    /// Room for a copy of the scores, reused by every token.
    scratch: Vec<f32>,
    system_open: Vec<i32>,
    system_close_user_open: Vec<i32>,
    user_open: Vec<i32>,
    assistant_open: Vec<i32>,
    cut_marker: Vec<i32>,
}

impl std::fmt::Debug for Generator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Generator")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl Generator {
    /// Loads the chat model at `model_path` (a text GGUF) and makes a context for it.
    ///
    /// Options are checked first, then the file (it must exist, be a file and start with the GGUF magic), then the
    /// model: it must have a decoder and no encoder, a chat template that is ChatML with a thinking block, and the
    /// special tokens that template uses.
    pub fn open(
        model_path: impl AsRef<Path>,
        options: &GeneratorOptions,
    ) -> Result<Generator, Error> {
        let path = model_path.as_ref();
        options.validate()?;
        check_file(path)?;
        let processor = options.device == Device::Processor;
        let model = Model::load(path, processor)?;
        if model.has_encoder() || !model.has_decoder() {
            return Err(Error::NotAChatModel(
                "it must have a decoder and no encoder",
            ));
        }
        let trained = model.n_ctx_train();
        if options.context_tokens as usize > trained {
            return Err(Error::ContextTooLarge {
                requested: options.context_tokens,
                trained,
            });
        }
        let template = model
            .chat_template()
            .ok_or(Error::NotAChatModel("the model file has no chat template"))?;
        check_template(&template)?;
        let special = |text: &str| -> Result<Vec<i32>, Error> {
            let tokens = model.tokenize_text(text, true)?;
            if tokens.is_empty() {
                return Err(Error::NotAChatModel("a word of the template has no token"));
            }
            Ok(tokens)
        };
        // Each special word must be one token of its own, or text that spells it would not be told apart from it.
        let mut marks = Vec::new();
        for word in ["<|im_start|>", "<|im_end|>", "<think>", "</think>"] {
            match special(word)?.as_slice() {
                [one] => marks.push(*one),
                _ => {
                    return Err(Error::NotAChatModel(
                        "a special word of the template is not a single token",
                    ));
                }
            }
        }
        // The template ends every turn with <|im_end|>; if the model did not end its turn on it, it would never stop.
        if !model.is_end_of_generation(marks[1]) {
            return Err(Error::NotAChatModel(
                "<|im_end|> is not a token that ends a turn in this model",
            ));
        }
        let banned = banned_tokens(&model, &marks[2..])?;
        let system_open = special(chat::SYSTEM_OPEN)?;
        let system_close_user_open = special(&format!("{}{}", chat::CLOSE, chat::USER_OPEN))?;
        let user_open = special(chat::USER_OPEN)?;
        let assistant_open = special(&format!("{}{}", chat::CLOSE, chat::ASSISTANT_OPEN))?;
        let cut_marker = model.tokenize_text(CUT_MARKER, false)?;
        let config = GenConfig {
            n_ctx: options.context_tokens,
            n_batch: options.batch_tokens,
            threads: options.threads.map(check_threads).transpose()?,
            offload: !processor,
        };
        let context = GenContext::new(&model, &config)?;
        let generator = Generator {
            context,
            model,
            options: options.clone(),
            template,
            banned,
            scratch: Vec::new(),
            system_open,
            system_close_user_open,
            user_open,
            assistant_open,
            cut_marker,
        };
        generator.check_against_llama_cpp()?;
        Ok(generator)
    }

    /// llama.cpp's own rendering of the same chat, with the model's template, must be the start of ours: ours adds
    /// only the empty thinking block that the template writes when thinking is off.
    fn check_against_llama_cpp(&self) -> Result<(), Error> {
        let Some(theirs) =
            Model::apply_chat_template(&self.template, &[("system", "Sys"), ("user", "Usr")])
        else {
            return Err(Error::NotAChatModel(
                "llama.cpp does not know the model's chat template",
            ));
        };
        let ours = chat::render("Sys", "Usr");
        match ours.strip_prefix(theirs.as_str()) {
            Some("<think>\n\n</think>\n\n") => Ok(()),
            _ => Err(Error::NotAChatModel(
                "the template written here differs from the one llama.cpp makes from the model's",
            )),
        }
    }

    /// Changes the processor threads for the steps that follow.
    pub fn set_threads(&mut self, threads: NonZeroU32) -> Result<(), Error> {
        self.context.set_threads(check_threads(threads)?);
        Ok(())
    }

    /// Tokens the context holds.
    pub fn context_tokens(&self) -> usize {
        self.context.n_ctx()
    }

    /// The model's own chat template (Jinja source), which this generator's prompt was checked against.
    pub fn chat_template(&self) -> &str {
        &self.template
    }

    /// Parameters of the model.
    pub fn model_parameters(&self) -> u64 {
        self.model.n_params()
    }

    /// Bytes of the model's weights.
    pub fn model_bytes(&self) -> u64 {
        self.model.size_bytes()
    }

    /// Whether `token` is a control token of the model (`<|im_start|>`, `<|im_end|>` and the like).
    pub fn is_control_token(&self, token: i32) -> bool {
        self.model.is_control(token)
    }

    /// Whether `token` stands for plain text (an ordinary piece of a word or a byte), and not for a control, an unknown,
    /// an unused or a user-defined token such as `<think>` or `<tool_call>`.
    pub fn is_plain_text_token(&self, token: i32) -> bool {
        self.model.is_plain(token)
    }

    /// The prompt as text, with the words of the template and nothing parsed.
    pub fn render_prompt(&self, request: &Request<'_>) -> String {
        chat::render(request.system, request.user)
    }

    /// Tokens of one text, as the prompt would count them: no special tokens parsed or added, and a special token's
    /// spelling in the text made into plain text. At most [`MAX_TEXT_BYTES`] bytes, or [`Error::TextTooLong`].
    pub fn token_count(&self, text: &str) -> Result<usize, Error> {
        Ok(self.tokenize(text, false)?.len())
    }

    /// The token numbers of `text`, none added. With `special_words` true a special word spelled in the text (`<|im_end|>`)
    /// becomes its token; the prompt is never made that way from a person's text, this is for checking it.
    ///
    /// With `special_words` false every token is plain text, as in a prompt (see [`Error::SpecialTokenInText`]). At most
    /// [`MAX_TEXT_BYTES`] bytes of text, or [`Error::TextTooLong`].
    pub fn tokenize(&self, text: &str, special_words: bool) -> Result<Vec<i32>, Error> {
        if text.len() > MAX_TEXT_BYTES {
            return Err(Error::TextTooLong { len: text.len() });
        }
        if special_words {
            self.model.tokenize_text(text, true)
        } else {
            self.model.tokenize_plain(text)
        }
    }

    /// The prompt of a request: the template's words as special tokens, the two texts as plain text, and the user text
    /// cut in the middle or refused when it does not fit.
    pub fn prompt(&self, request: &Request<'_>) -> Result<Prompt, Error> {
        request.validate(self.options.batch_tokens as usize, self.context.n_ctx())?;
        let budget = prompt_budget(self.context.n_ctx(), request.max_tokens as usize);
        // The model's template trims both texts.
        let (system_text, user_text) = (request.system.trim(), request.user.trim());
        let system = self.model.tokenize_plain(system_text)?;
        let mut tokens: Vec<i32> = Vec::new();
        if system_text.is_empty() {
            tokens.extend_from_slice(&self.user_open);
        } else {
            tokens.extend_from_slice(&self.system_open);
            tokens.extend_from_slice(&system);
            tokens.extend_from_slice(&self.system_close_user_open);
        }
        let fixed = tokens.len() + self.assistant_open.len();
        if fixed + MIN_USER_TOKENS > budget {
            return Err(Error::PromptHasNoRoom { fixed, budget });
        }
        let allowed = budget - fixed;
        // A text far past the room is cut by bytes before it is tokenised, so the time never depends on its size.
        let byte_room = allowed * MAX_BYTES_PER_TOKEN;
        let mut cut_tokens = 0usize;
        let text = if user_text.len() > byte_room {
            if request.overflow == Overflow::Refuse {
                return Err(Error::PromptTooLong {
                    tokens: user_text.len().div_ceil(self.model.max_piece_bytes()),
                    allowed,
                });
            }
            let text = cut_text_middle(user_text, byte_room, CUT_MARKER);
            cut_tokens += (user_text.len() - text.len()).div_ceil(MAX_BYTES_PER_TOKEN);
            std::borrow::Cow::Owned(text)
        } else {
            std::borrow::Cow::Borrowed(user_text)
        };
        let mut user = self.model.tokenize_plain(&text)?;
        if user.len() > allowed {
            if request.overflow == Overflow::Refuse {
                return Err(Error::PromptTooLong {
                    tokens: user.len(),
                    allowed,
                });
            }
            cut_tokens += cut_middle(&mut user, allowed, &self.cut_marker);
        }
        tokens.extend_from_slice(&user);
        tokens.extend_from_slice(&self.assistant_open);
        Ok(Prompt {
            tokens,
            cut: (cut_tokens > 0).then_some(cut_tokens),
        })
    }

    /// Starts an answer and returns its steps. Each `next()` does one step: one piece of the prompt, or one run of
    /// tokens, and then gives the caller the time to measure it, rest, or stop by dropping the run. After an error the
    /// run ends. Dropping it early is fine.
    pub fn start(&mut self, request: &Request<'_>) -> Result<Run<'_>, Error> {
        let prompt = self.prompt(request)?;
        self.context.clear()?;
        // The tokens that open and close a thinking block are never chosen, but a model told to write `<think>` tags can
        // spell them as plain text; that ends the answer too, so no text of ours holds a thinking block.
        let mut stops: Vec<&str> = request.stop.to_vec();
        stops.extend(THINKING_TAGS);
        let filter = Filter::new(&stops, request.max_sentences.map(NonZeroU32::get));
        Ok(Run {
            generator: self,
            prompt: prompt.tokens,
            prompt_cut: prompt.cut,
            decoded: 0,
            chunk: request.prompt_chunk as usize,
            run_tokens: request.run_tokens as usize,
            max_tokens: request.max_tokens as usize,
            penalty: request.repeat_penalty,
            generated: Vec::new(),
            text: String::new(),
            filter,
            guard: LoopGuard::default(),
            bytes: Vec::new(),
            phase: Phase::Prompt,
            started: Instant::now(),
            prompt_time: Duration::ZERO,
            generate_time: Duration::ZERO,
        })
    }

    /// The whole answer, with no rest between steps.
    pub fn generate(&mut self, request: &Request<'_>) -> Result<Generation, Error> {
        self.generate_with(request, |_| Flow::Continue)
    }

    /// The whole answer, calling `hook` after every step: the place to rest (sleep) and to stop. A step ends in a
    /// `llama_decode` call and its wait for the GPU, so what the hook is told about a step's time is the work.
    pub fn generate_with(
        &mut self,
        request: &Request<'_>,
        mut hook: impl FnMut(&Event) -> Flow,
    ) -> Result<Generation, Error> {
        let mut run = self.start(request)?;
        while let Some(event) = run.next() {
            let event = event?;
            if let Event::Done(generation) = event {
                hook(&Event::Done(generation.clone()));
                return Ok(generation);
            }
            if hook(&event) == Flow::Stop {
                return run.stop();
            }
        }
        // `next` always ends with `Done`; reaching here would be a bug of this crate.
        Err(Error::Internal("a run ended without a final answer"))
    }
}

/// The file checks that are the encoder's, and a look at the first four bytes: llama.cpp is not asked to read a file that
/// is not a GGUF.
fn check_file(path: &Path) -> Result<(), Error> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            return Err(Error::ModelUnreadable {
                path: path.to_path_buf(),
                reason: "it is not a file".into(),
            });
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::ModelMissing {
                path: path.to_path_buf(),
            });
        }
        Err(e) => {
            return Err(Error::ModelUnreadable {
                path: path.to_path_buf(),
                reason: e.to_string(),
            });
        }
    }
    use std::io::Read;
    let mut magic = [0u8; 4];
    let read = std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut magic));
    match read {
        Ok(()) if &magic == b"GGUF" => Ok(()),
        Ok(()) => Err(Error::NotGguf {
            path: path.to_path_buf(),
        }),
        // Shorter than four bytes.
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Err(Error::NotGguf {
            path: path.to_path_buf(),
        }),
        Err(e) => Err(Error::ModelUnreadable {
            path: path.to_path_buf(),
            reason: e.to_string(),
        }),
    }
}

/// The model's template, as Jinja source, must be the ChatML one with a thinking switch: the words this crate writes
/// are only right for that.
fn check_template(template: &str) -> Result<(), Error> {
    if chat::template_agrees(template) {
        Ok(())
    } else {
        Err(Error::NotAChatModel(
            "the model's chat template is not ChatML with a thinking switch",
        ))
    }
}

/// Tokens that may never come out of the model: every control, unknown or unused token that is not the end of a turn,
/// and the thinking tokens named in `thinking`. At least one token must end a turn.
fn banned_tokens(model: &Model, thinking: &[i32]) -> Result<Vec<i32>, Error> {
    use llama_sys as sys;
    const UNWANTED: u32 = sys::llama_token_attr_LLAMA_TOKEN_ATTR_CONTROL
        | sys::llama_token_attr_LLAMA_TOKEN_ATTR_UNKNOWN
        | sys::llama_token_attr_LLAMA_TOKEN_ATTR_UNUSED;
    let mut banned = Vec::new();
    let mut ends_of_turn = 0usize;
    for token in 0..i32::try_from(model.n_vocab()).unwrap_or(i32::MAX) {
        if model.is_end_of_generation(token) {
            ends_of_turn += 1;
        } else if model.attr(token).is_some_and(|a| a & UNWANTED != 0) {
            banned.push(token);
        }
    }
    if ends_of_turn == 0 {
        return Err(Error::NotAChatModel(
            "the vocabulary has no end-of-turn token",
        ));
    }
    for &token in thinking {
        if !model.is_end_of_generation(token) && !banned.contains(&token) {
            banned.push(token);
        }
    }
    banned.sort_unstable();
    Ok(banned)
}

/// Why an answer ended once the text held back is released: if that text was itself cut (the sentence limit or a stop
/// string reached only now), that is the reason.
fn reason_after_rest(reason: FinishReason, cut: Option<Cut>) -> FinishReason {
    match cut {
        Some(Cut::StopString) => FinishReason::StopString,
        Some(Cut::SentenceLimit) => FinishReason::SentenceLimit,
        None => reason,
    }
}

#[derive(Debug)]
enum Phase {
    /// Reading the prompt.
    Prompt,
    /// Writing the answer.
    Generate,
    /// The answer ended; `Done` is next.
    Finishing(Generation),
    /// `Done` was given.
    Ended,
}

/// The steps of one answer, from [`Generator::start`]. Like the generator it borrows, it is neither `Send` nor `Sync`.
pub struct Run<'a> {
    generator: &'a mut Generator,
    prompt: Vec<i32>,
    prompt_cut: Option<usize>,
    /// Tokens of the prompt already read.
    decoded: usize,
    chunk: usize,
    run_tokens: usize,
    max_tokens: usize,
    penalty: f32,
    /// Tokens written (at most `max_tokens`).
    generated: Vec<i32>,
    text: String,
    filter: Filter,
    guard: LoopGuard,
    /// Bytes of one token's text, reused.
    bytes: Vec<u8>,
    phase: Phase,
    started: Instant,
    prompt_time: Duration,
    generate_time: Duration,
}

impl Run<'_> {
    /// Ends the answer now: what was written is kept, with [`FinishReason::Stopped`].
    pub fn stop(mut self) -> Result<Generation, Error> {
        match std::mem::replace(&mut self.phase, Phase::Ended) {
            // The step that was just given ended the answer by itself: that is the answer, with its own reason.
            Phase::Finishing(generation) => return Ok(generation),
            Phase::Ended => {
                return Err(Error::InvalidRequest(
                    "the answer was already given, or the run failed",
                ));
            }
            Phase::Prompt | Phase::Generate => {}
        }
        // Text held back in case it began a stop string did not: the caller ended it.
        let rest = self.filter.finish();
        self.text.push_str(&rest.text);
        Ok(self.generation(FinishReason::Stopped))
    }

    fn generation(&self, finish: FinishReason) -> Generation {
        Generation {
            text: self.text.clone(),
            finish,
            prompt_tokens: self.decoded,
            prompt_cut_tokens: self.prompt_cut,
            generated_tokens: self.generated.len(),
            prompt_time: self.prompt_time,
            generate_time: self.generate_time,
            total_time: self.started.elapsed(),
        }
    }

    fn step_prompt(&mut self) -> Result<Event, Error> {
        let end = (self.decoded + self.chunk).min(self.prompt.len());
        let started = Instant::now();
        let outcome = self
            .generator
            .context
            .decode(&mut self.prompt[self.decoded..end])?;
        let took = started.elapsed();
        if outcome == Decoded::NoRoom {
            // The prompt budget leaves room; llama.cpp saying otherwise is a fault, not a finished answer.
            return Err(Error::DecodeFailed { code: 1 });
        }
        let chunk = end - self.decoded;
        self.decoded = end;
        self.prompt_time += took;
        if self.decoded == self.prompt.len() {
            self.phase = Phase::Generate;
        }
        Ok(Event::Prompt {
            done: self.decoded,
            total: self.prompt.len(),
            chunk,
            took,
        })
    }

    /// Writes up to `run_tokens` tokens. Returns the step's event, or `None` when the answer ended without a token to
    /// report (then the phase says so).
    fn step_generate(&mut self) -> Result<Option<Event>, Error> {
        let started = Instant::now();
        let mut run_text = String::new();
        let mut tokens_in_run = 0usize;
        let mut finish = None;
        while tokens_in_run < self.run_tokens {
            let g = &mut *self.generator;
            let scores = g.context.scores()?;
            let from = self.generated.len().saturating_sub(PENALTY_WINDOW);
            let token = pick(
                scores,
                &g.banned,
                &self.generated[from..],
                self.penalty,
                &mut g.scratch,
            )?;
            if g.model.is_end_of_generation(token) {
                finish = Some(FinishReason::EndOfTurn);
                break;
            }
            self.generated.push(token);
            tokens_in_run += 1;
            self.bytes.clear();
            g.model.append_piece(token, &mut self.bytes)?;
            let out = self.filter.push(&self.bytes);
            self.text.push_str(&out.text);
            run_text.push_str(&out.text);
            if let Some(cut) = out.cut {
                finish = Some(match cut {
                    Cut::StopString => FinishReason::StopString,
                    Cut::SentenceLimit => FinishReason::SentenceLimit,
                });
                break;
            }
            if self.guard.push(token) {
                finish = Some(FinishReason::Loop);
                break;
            }
            // `MAX_ANSWER_BYTES`: a token can be spelled with many bytes, so the tokens alone do not bound the text.
            if self.generated.len() >= self.max_tokens || answer_is_full(self.text.len()) {
                finish = Some(FinishReason::MaxTokens);
                break;
            }
            if self.prompt.len() + self.generated.len() >= g.context.n_ctx() {
                finish = Some(FinishReason::ContextFull);
                break;
            }
            let mut one = [token];
            if g.context.decode(&mut one)? == Decoded::NoRoom {
                finish = Some(FinishReason::ContextFull);
                break;
            }
        }
        if let Some(reason) = finish {
            // The text held back could not become a stop string any more, so it belongs to the answer. (After a cut
            // the filter has nothing left.) The sentence limit can still be reached in that last piece of text.
            let rest = self.filter.finish();
            self.text.push_str(&rest.text);
            run_text.push_str(&rest.text);
            finish = Some(reason_after_rest(reason, rest.cut));
        }
        let took = started.elapsed();
        self.generate_time += took;
        let event = (tokens_in_run > 0).then_some(Event::Text {
            text: run_text,
            tokens: self.generated.len(),
            took,
        });
        if let Some(reason) = finish {
            self.phase = Phase::Finishing(self.generation(reason));
        }
        Ok(event)
    }
}

impl Iterator for Run<'_> {
    type Item = Result<Event, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            match &self.phase {
                Phase::Ended => return None,
                Phase::Prompt => {
                    let item = self.step_prompt();
                    if item.is_err() {
                        self.phase = Phase::Ended;
                    }
                    return Some(item);
                }
                Phase::Generate => match self.step_generate() {
                    Ok(Some(event)) => return Some(Ok(event)),
                    // The answer ended with no token in this step: go on to `Done`.
                    Ok(None) => {}
                    Err(error) => {
                        self.phase = Phase::Ended;
                        return Some(Err(error));
                    }
                },
                Phase::Finishing(_) => {
                    let Phase::Finishing(generation) =
                        std::mem::replace(&mut self.phase, Phase::Ended)
                    else {
                        return None;
                    };
                    return Some(Ok(Event::Done(generation)));
                }
            }
        }
    }
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        // The next answer empties the memory again before it starts and reports it if that fails, so a failure here
        // has no one to tell.
        let _ = self.generator.context.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `T: Send` must not hold; the same method as the encoder's tests (the call is ambiguous, so it does not compile,
    /// if `T` is `Send`).
    trait AmbiguousIfSend<A> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    impl<T: ?Sized + Send> AmbiguousIfSend<u8> for T {}

    trait AmbiguousIfSync<A> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSync<()> for T {}
    impl<T: ?Sized + Sync> AmbiguousIfSync<u8> for T {}

    #[test]
    fn the_generator_and_its_handles_are_neither_send_nor_sync() {
        // These lines are the test: they stop compiling if one of the types becomes Send or Sync.
        <Generator as AmbiguousIfSend<_>>::check();
        <Generator as AmbiguousIfSync<_>>::check();
        <Run<'static> as AmbiguousIfSend<_>>::check();
        <Run<'static> as AmbiguousIfSync<_>>::check();
        <crate::ffi::GenContext as AmbiguousIfSend<_>>::check();
        <crate::ffi::GenContext as AmbiguousIfSync<_>>::check();
    }

    #[test]
    fn answers_and_prompts_can_cross_threads() {
        fn assert_send<T: Send>() {}
        assert_send::<Generation>();
        assert_send::<Prompt>();
        assert_send::<Request<'static>>();
        assert_send::<Event>();
    }

    #[test]
    fn the_defaults_are_the_documented_ones() {
        let o = GeneratorOptions::default();
        assert_eq!(
            (o.context_tokens, o.batch_tokens, o.device, o.threads),
            (2048, 512, Device::Metal, None)
        );
    }

    #[test]
    fn a_request_has_the_documented_defaults_and_they_are_valid() {
        let r = Request::new("s", "u");
        assert_eq!(
            (
                r.max_tokens,
                r.prompt_chunk,
                r.run_tokens,
                r.overflow,
                r.repeat_penalty
            ),
            (128, 128, 4, Overflow::CutMiddle, 1.0)
        );
        assert!(r.validate(512, 2048).is_ok());
    }

    #[test]
    fn a_batch_larger_than_the_context_is_refused() {
        let o = GeneratorOptions {
            context_tokens: 256,
            batch_tokens: 512,
            ..GeneratorOptions::default()
        };
        assert!(matches!(o.validate(), Err(Error::InvalidOptions(_))));
    }

    #[test]
    fn a_context_over_the_limit_is_refused() {
        let o = GeneratorOptions {
            context_tokens: MAX_CONTEXT_TOKENS + 256,
            ..GeneratorOptions::default()
        };
        assert!(matches!(o.validate(), Err(Error::InvalidOptions(_))));
    }

    #[test]
    fn the_largest_context_is_accepted() {
        let o = GeneratorOptions {
            context_tokens: MAX_CONTEXT_TOKENS,
            ..GeneratorOptions::default()
        };
        assert!(o.validate().is_ok());
    }

    #[test]
    fn a_penalty_below_one_is_refused() {
        let mut r = Request::new("s", "u");
        r.repeat_penalty = 0.5;
        assert!(r.validate(512, 2048).is_err());
    }

    #[test]
    fn a_system_text_over_the_limit_is_refused() {
        let long = "a".repeat(MAX_SYSTEM_BYTES + 1);
        let r = Request::new(&long, "u");
        assert!(r.validate(512, 2048).is_err());
    }

    #[test]
    fn more_sentences_than_sixteen_are_refused() {
        let mut r = Request::new("s", "u");
        r.max_sentences = NonZeroU32::new(17);
        assert!(r.validate(512, 2048).is_err());
    }

    #[test]
    fn a_cut_found_when_the_held_text_is_released_is_the_reason() {
        use FinishReason::*;
        assert_eq!(
            reason_after_rest(EndOfTurn, Some(Cut::SentenceLimit)),
            SentenceLimit
        );
        assert_eq!(
            reason_after_rest(MaxTokens, Some(Cut::StopString)),
            StopString
        );
    }

    #[test]
    fn with_no_cut_the_reason_stays() {
        use FinishReason::*;
        for reason in [EndOfTurn, MaxTokens, ContextFull, Loop] {
            assert_eq!(reason_after_rest(reason, None), reason);
        }
    }
}
