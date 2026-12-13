# Port spec: pictures, screenshots, sound and video (the Swift media pipeline) to Rust

**Parked 2026-12-13:** the owner keeps the Swift engine for pictures, sound and video (it already runs on Linux and
Windows through its portable path with ffmpeg). This plan is for the day that changes, e.g. if Swift does not work on
Linux or Windows in practice. Some parts are worth doing whatever happens and are listed as live work in
[ROADMAP.md](ROADMAP.md) §5: a Rust `estimate` for setup (§9.12) and the `speed` check.

Written 2026-12-13 from a read of the Swift sources, for phase 5 of [ROADMAP.md](ROADMAP.md), in the form of
[DOCUMENTS-PORT.md](DOCUMENTS-PORT.md). Every claim about Swift has a file:line; the Swift sources are the authority where
this file and they disagree. "A" = Platform/Apple (macOS), "P" = Platform/Portable (Linux, Windows). Paths are from the
repo root; `Sources/DigUpKit/` is left out of Swift paths. Numbers marked **proposed** have not been measured; each is
measured in the slice that introduces it and written down with its date, or changed. "DECISIONS row N" is a numbered row
of rust/DECISIONS.md; `rust/DECISIONS.md:N` is a line of that file (the unnumbered rows).

## The decisions this plan was written to (2026-12-13; none is in force while it is parked)

1. **Media meaning in a worker of its own.** Pictures, screenshots, video frames and sound are embedded by a separate
   media worker process. It loads the full EmbeddingGemma 2: the text model and `mmproj-embeddinggemma-2-Q8_0.gguf`, the
   image and audio encoders (ModelFiles.swift:28-32), about 870 MB at its peak. It runs only while media is being
   embedded, never while the indexer's text encoder is loaded, and quits when done. It is exempt from the 400 MB limit,
   and it is the only process that is. Everything else stays under 400 MB.
2. **Decoding is done by ffmpeg** on every system, the Mac included. It is decode-only and LGPL, built by
   `scripts/build-ffmpeg.sh`.
3. **`.doc`** gets a Rust reader, built separately. It is not part of this spec.

## 0. Corrections to common assumptions

- **On the Mac, the Swift engine does not use ffmpeg.**
  - AVFoundation decodes sound and video (Media+Apple.swift:1-3).
  - ImageIO decodes pictures, and AppKit draws the ones ImageIO can't read (Extractors+Apple.swift:12-65).
  - ffmpeg and stb are the P path only: `#if !canImport(AVFoundation)` (Media+Portable.swift:3) and
    `#if !canImport(ImageIO)` (Images+Portable.swift:3). The P path cannot be built on a Mac, so the only Swift oracle on
    this Mac is A (§10).
- **The 256 px minimum is on the long side:** `max(width, height) >= minSide` (Extractors+Apple.swift:25;
  Images+Portable.swift:21, 32).
- **Batches of 8 are not model batches.** They are the unit of reading and committing (Indexer.swift:275-291). The model
  takes one picture or one sound window per call (LlamaEmbedder.swift:147-156, 169-196).
- **A picture is resized twice, with a re-encode in between:**
  1. To 1024 px on the long side (photos) or 1536 (screenshots), never enlarged (Indexer.swift:417).
  2. Written as JPEG (photos: 0.9 on A, quality 90 on P) or PNG (screenshots) (Extractors+Apple.swift:72-79;
     Images+Portable.swift:146-150).
  3. Decoded again by mtmd's own reader, stb (LlamaEmbedder.swift:198-217).
  4. Resized to fill the token budget with a Pillow-exact bicubic (LlamaEmbedder.swift:222-236; ImageSizing.swift:9-27,
     31-130).
- **A screenshot's OCR row has modality `none`:** it has no vector, and `addSegment` writes `none` for any segment without
  one (IndexStore.swift:437-450). The words are for keywords only (Indexer.swift:555-560). Screenshots also have
  `ocr_chars` in their info (Indexer.swift:563).
- **Video frames are compared with the last frame kept, not the previous one** (Media+Apple.swift:87-89;
  Media+Portable.swift:154-161). A and P compute that hash differently (§4.2).
  - A frame's time is the actual time on A (Media+Apple.swift:92) and the nominal grid time on P
    (Media+Portable.swift:149).
- **A frame or sound window whose vector failed is still stored,** without a vector, and the file is `done`
  (Indexer.swift:695-701, 712-726). A picture whose vector failed fails the whole file (Indexer.swift:549-552).
- **Datasets are detected per folder and kind, but removed per folder.** Once one kind trips the rule, every picture, sound
  and video file in that folder goes (Crawler.swift:190-204; Rules.swift:198-214). Screenshots, the chosen folders
  themselves and the code index are exempt.
- **What counts as media differs by system.** The Mac goes by the type system, through UTType conformance
  (Files+Apple.swift:27-30). P goes by three lists of extensions (Files+Portable.swift:14-23).
- **Rust already has the search arithmetic:** `Modality`, `modality_means`, `meaning` and `kind_hints`, ported and
  differential-tested (rust/crates/engine/src/query.rs:112, 225, 246-333; search.rs:817 uses the hints). It runs with a
  single group: the scale is made from one set of sums (rust/crates/engine/src/rank.rs:22-24;
  rust/crates/app/src/search.rs:631).
- **mtmd is linked but not bound.**
  - `Vendor/llama` ships mtmd, with `mtmd.h` and `mtmd-helper.h`, and its 84 `mtmd_`/`clip_` symbols.
  - The llama-sys allowlist names no mtmd function (rust/crates/llama-sys/build.rs:10-56).
  - It also lacks `llama_batch_ext_add_embd` and `llama_model_n_embd_inp`, which Swift uses to feed the encoder's rows
    (LlamaEmbedder.swift:103, 283-288).

## 1. File types and routing

| kind | extensions (P, Files+Portable.swift:14-23) | A | Rust today |
|---|---|---|---|
| image, screenshot | jpg jpeg jpe jfif png gif bmp tif tiff webp heic heif avif psd tga pnm ppm pgm cr2 nef arw dng raf orf rw2 | `conforms(.image)` (Files+Apple.swift:28) | no |
| audio | mp3 m4a m4b aac wav wave flac ogg oga opus aiff aif wma amr caf mka | `conforms(.audio)` (:30) | no |
| video | mp4 m4v mov mkv webm avi wmv flv 3gp 3g2 mpg mpeg m2v ogv mxf, and ts/mts/m2ts when sniffed | `conforms(.movie)` (:29) | no |

- **Routing order** is the same on A (Files+Apple.swift:10-32) and P (Files+Portable.swift:26-46):
  1. excluded extensions → "excluded type";
  2. `m4p` → "copy-protected" (Rules.swift:28-30);
  3. ts/mts/m2ts: a placeholder file → "in the cloud, not downloaded"; an MPEG-TS → video; anything else is code or data;
  4. documents, then code;
  5. on A, the type system's source code or script → code or data;
  6. pdf;
  7. image, video, audio.
- **MPEG-TS sniff** (Rules.swift:115-123): at least 400 bytes, with `0x47` at offsets 0, 188 and 376, or at 4, 196 and 388.
- **Screenshot** (Rules.swift:125-134):
  - A only: the xattr `com.apple.metadata:kMDItemIsScreenCapture` (Files+Apple.swift:63-66);
  - or a name starting with "Screenshot", "Screen Shot", "CleanShot" or "SCR-" (Rules.swift:42), case-sensitive;
  - or a parent folder named "Screenshots", case-insensitive.

  A changed kind re-queues the file (Indexer.swift:105).
- **Inside a code project only screenshots are kept** (Crawler.swift:172-188; markers Rules.swift:17-22, 174-179).
  - The Rust crawl drops every file inside a project, with no exception for screenshots
    (rust/crates/crawl/src/walk.rs:273-294). The port adds the exception.
- **Datasets** (Rules.swift:181-214; Crawler.swift:190-204):
  - A group is the files of one folder and one kind (image, audio or video), from folders that are not chosen roots.
  - A group of ≥ 300 files of which ≥ 70% have machine-made names makes its folder a dataset.
  - Then every picture, sound and video file in that folder is left out as "dataset".
  - Machine-made names (`looksMachineNamed`, :185-190):
    - not a camera name: prefixes `img dsc pxl mvimg vid gopr dji photo whatsapp screenshot`, :181;
    - not a name that starts with a date, :193-196;
    - and matching `^[0-9a-f]{8,}([-_][0-9a-f]{4,})*$` or `^[a-z]{0,16}[-_. ]?\d{3,}([-_.]\d+)*$` on the lowercased stem.
- **Packages:** `photoslibrary`/`photolibrary` → "Photos library"; other bundles → "app or bundle" (Crawler.swift:112-117).
- **Order of the first pass:** screenshot, image, pdf, doc, audio, video, then newest first (Model.swift:10-13). This is
  already Rust's `kind_rank` (rust/crates/store/src/schema.rs:16-27).
- **The shell gives every file one owner:** Swift gets `--exclude-ext` for what Rust owns (shell/src-tauri/src/engines.rs:40-69).
  - Screenshots and photos share extensions, so ownership by extension cannot split them: the two move to Rust together
    (slice M8).

## 2. Pictures and screenshots

### 2.1 Decoding and the first resize (`ImageExtractor.prepare`)
- **Called with** `maxPixel` 1536 for screenshots and 1024 for photos, `minSide` 256, PNG for screenshots and JPEG for
  photos (Indexer.swift:410-421).
- **A** (Extractors+Apple.swift:18-39):
  - `CGImageSource` with no cache. The size is the stored pixel width and height, before orientation (:22-24).
    `max < 256` → `tooSmall` → `skipped` "small image W×H" (Extractors.swift:14; Indexer.swift:423-424).
  - A thumbnail is made from the image always, with the transform applied, its long side at most `maxPixel` (:26-33).
    ImageIO decodes straight to that size, so a 48 MP photo is never decoded in full.
  - It is written as PNG, or as JPEG at quality 0.9 (:72-79). `taken` is EXIF DateTimeOriginal as written
    ("2024:05:17 10:30:00") (:36-38).
  - What ImageIO can't open (SVG) is drawn by AppKit, transparent parts white. Its size in points stands for pixels, and
    it has no `taken` (:44-65).
- **P** (Images+Portable.swift:14-43):
  - EXIF is read from the headers (Platform/Portable/EXIF.swift): orientation, `tiled` and DateTimeOriginal.
  - Pictures stb reads (JPEG, PNG, BMP, GIF, PSD, TGA, PNM): the size as stored (`stbi_info`), a minimum-side check,
    decoded in full, then turned by the EXIF orientation (:110-134).
  - Anything else:
    - RAW extensions fail: "RAW pictures (CR2) aren't read on this system yet" (:67-70).
    - A tiled TIFF fails: "tiled TIFF pictures aren't read on this system yet" (:26-28).
    - The rest goes through ffmpeg to a PPM down a pipe, already turned (:49-64), and its size is the size as shown
      (:30-31).
  - Errors: "ffmpeg isn't installed (HEIC, WebP and TIFF pictures need it)"; "this ffmpeg can't read HEIC (8.1 can)";
    "can't decode image".
  - If the long side is over `maxPixel`, it is scaled with `stbir_resize_uint8_srgb`, each side `round(side × scale)`
    (:34-39). It is written by stb as PNG, or as JPEG at quality 90 (:146-150).
- **Fixtures:** Tests/DigUpKitTests/Pictures holds a 400×240 pattern of four coloured quadrants, stored turned
  (orientation 6), as jpg, heic, webp and tiff, plus an avif. Each must come out as shown, with its date
  (Tests/DigUpKitTests/ImageTests.swift:21-33).

### 2.2 OCR (screenshots only)
- **A** (Extractors+Apple.swift:86-109):
  - The picture is read at full resolution by `CGImageSourceCreateImageAtIndex`, with no orientation applied (:67-70).
  - `VNRecognizeTextRequest` runs with `.accurate`, language correction on and automatic language detection. The top
    candidate of each observation is kept, the lines joined by "\n".
  - About 0.1 to 0.24 s a screenshot (:86; Indexer.swift:219-220).
- **P:** none. `OCR.isAvailable = false`, so a screenshot has its picture vector and its name (Images+Portable.swift:73-78).
- **Rust:** the same Vision call is already ported for PDF pages (rust/crates/pdf/src/ocr.rs:143,
  `text(&Bitmap)`). It lives in the `pdf` crate, which the engine does not link.

### 2.3 Embedding
- **Budgets:** photo 140, screenshot 280, video frame 70, PDF page 280 soft tokens (Model.swift:61-64). The allowed values
  are 70, 140, 280, 560 and 1120 (LlamaEmbedder.swift:16, 149).
- **mtmd context** (LlamaEmbedder.swift:79-96):
  - `use_gpu = !cpuOnly`, `print_timings = false`, `warmup = true`;
  - `image_min_tokens = 1`, so mtmd never rescales, and `image_max_tokens = 1120`;
  - its thread count off the Mac.
- **Text context** (:60-70):
  - `n_ctx = n_batch = n_ubatch = 2048`, `n_seq_max = 16`;
  - `kv_unified`, embeddings on, mean pooling.

  One input is one sequence, run alone through `llama_process` (:169-196).
- **Per input** (:169-196):
  1. The file is read by `mtmd_helper_bitmap_init_from_file`; on Windows the bytes go through `_from_buf` (:200-211). A
     video is refused (:212-216), and a picture that turns out to be audio, or the reverse, is refused (:218-221).
  2. `ImageSizing.targetSize` (ImageSizing.swift:9-27): fill `budget × 9` patches of 16 px, aspect kept, each side
     rounded down to a multiple of 48. One side at zero → 48 for it, the other `min(long/short × 48, maxSide)`. Both at
     zero → "image too thin to embed".
  3. If the size changes, `resizeBicubic`: Pillow's filter, a = −0.5, the kernel widened when shrinking, 22-bit fixed
     point; horizontal pass first (:31-130).
  4. Audio: f32 samples at the model's rate. Over 30 s × rate they are cut to the first 30 s (:237-245).
  5. Tokenize with `mtmd_default_marker()` alone as the text, `add_special` and `parse_special` both true (:174-178).
  6. Text chunks are added as tokens. Media chunks: `mtmd_encode_chunk`, then `mtmd_get_output_embd`, whose rows are added
     with `llama_batch_ext_add_embd` (row width `n_embd_inp`) (:182-194).
  7. `llama_process(ENCODE)`, then `llama_get_embeddings_seq`, then L2-normalized (:301-314).
- **A failure in one input** is its own: no vector, and the error cut to 300 characters (:158-165).
- **Measured against mlx-vlm bf16:** cosine ≥ 0.999 on images, 0.9998 on a 30 s window (:5-12).
  - Reference vectors for fixed inputs: Tests/LlamaRuntimeTests/Reference holds `photo.jpg`, `screen.png`, `speech.wav`
    and `vectors.json`, with the names screen-280, photo-140, frame-70 and speech. They must agree at 0.999
    (Tests/LlamaRuntimeTests/ReferenceVectorTests.swift:18, 33).
  - The picture sizing has its own tests (Tests/LlamaRuntimeTests/ImageSizingTests.swift).

### 2.4 Rows and notes (`images`, Indexer.swift:540-568)
- **Per picture with a vector:**
  - one `image` segment, modality image, with no loc, excerpt or text;
  - for a screenshot whose OCR text is not empty, an `ocr` segment: modality none, the excerpt of the text, the text
    into FTS.
- **Info:**
  - `width`, `height` (the sizes of §2.1) and `taken` if present;
  - `ocr_chars` for screenshots (Swift `Character` count).
- **State and note:** `done`, with the note "ocr N chars" (screenshots) or none.
- **Read and embedded 8 at a time, one kind per batch** (Indexer.swift:275-291). Reading the next batch overlaps
  embedding this one (:215-248).

## 3. Sound

- **Windows** (A Media+Apple.swift:12-57, P Media+Portable.swift:82-122, the same arithmetic):
  - 16 kHz mono s16. `window` 30 s, `hop` 25 s, `minimum` 2 s (Model.swift:66-67).
  - A window is kept when its RMS (samples / 32768) is **> 0.003**: one at ≤ 0.003 is silence and is dropped
    (MediaExtractors.swift:30-35; Media+Apple.swift:32).
  - Each kept window is written as a 16 kHz mono 16-bit WAV (MediaExtractors.swift:37-48), with `start = offset/16000` and
    `end = (offset+count)/16000`.
  - **The tail:** `alreadyCovered = offset == 0 ? 0 : window − hop`. The rest is emitted whole when
    `buffer − alreadyCovered ≥ 2 s` (Media+Apple.swift:53-55; Media+Portable.swift:118-120).
  - **Duration:**
    - A: the asset's duration;
    - P: ffprobe's `format=duration`;
    - either way, if unknown, `(offset + buffer)/16000` (Media+Apple.swift:56; Media+Portable.swift:121).
- **A file with no audio stream** gives no windows (Media+Apple.swift:15; P via ffprobe, Media+Portable.swift:84).
- **The P commands** (Media+Portable.swift:56-57, 65-66, 99-100):
  - `ffprobe -v error -show_entries format=duration -of default=noprint_wrappers=1:nokey=1 <path>`;
  - the same with `stream=codec_type`;
  - `ffmpeg -v error -nostdin -i <path> -vn -ac 1 -ar 16000 -f s16le -`, read 64 KiB at a time, with an odd byte carried
    over.
- **Embedding:** mtmd's helper reads the WAV (miniaudio, at the model's rate) and cuts it at 30 s
  (LlamaEmbedder.swift:153-156, 237-245). There is no speech-to-text.
- **Rows** (Indexer.swift:690-704):
  - one `audio` segment per window: modality audio, `loc = start`, `loc_end = end`, no text;
  - a window whose vector failed is stored with no vector, modality none.
- **Info and states:**
  - info `duration` as `%.1f`;
  - `done` with the note "N windows, S s";
  - no windows → `skipped` "silent or shorter than 2 s", while the event note says "silent or too short".

## 4. Video

### 4.1 Frames
- **Step** `max(3.0, duration / 1200)`; the first frame at `min(0.5, duration / 2)`; at most 1,200 frames
  (Model.swift:65; Media+Apple.swift:64-81; Media+Portable.swift:128-134).
- **A:** `AVAssetImageGenerator`:
  - turned the way the track says, `maximumSize` 1024 × 1024 (shrinks only);
  - a tolerance of ±step/2;
  - times `stride(from: first, to: duration, by: step)`;
  - the frame time is `actualTime`, floored at 0;
  - written as JPEG 0.9 (Media+Apple.swift:72-93).
- **P:** one ffmpeg run (Media+Portable.swift:140-143):
  `-v error -nostdin -i <path> -an -vf "fps=fps=1/step:start_time=first:round=up,scale=1024:1024:force_original_aspect_ratio=decrease" -q:v 3 -f image2 <folder>/frame-<uuid>-%06d.jpg`.
  - It decodes every frame of the file.
  - The scale has no `min(iw, …)`, so a video smaller than 1024 px is **enlarged** to 1024.
  - Frame n is timed `first + n × step` (n counts the dropped frames too). Frames at or past `duration` are deleted
    (:150-153).
  - With no duration or no video stream: no frames (:132).
- **Dropping repeats:** an 8×8 average hash, compared with the last frame kept; within 4 bits, the frame is dropped
  (Media+Apple.swift:87-89; Media+Portable.swift:154-161).
  - On P, a frame stb cannot load is kept, and the last hash is not moved.
  - Each kept frame stands until the next kept frame starts; the last one until the duration (Media+Apple.swift:94-95;
    Media+Portable.swift:164-165).

### 4.2 The two hashes
- **A:** CoreGraphics draws the frame into an 8×8 DeviceGray context at low interpolation. Bit i is set when the cell is
  above the integer mean (Media+Apple.swift:110-126).
- **P:** cell (cx, cy) covers `x0 = cx·w/8`, `x1 = min(w, max(x0+1, (cx+1)·w/8))`, and the same for y. The cell value is
  the integer mean of `(299r + 587g + 114b)/1000`; bit i is set when the cell is above the integer mean of the cells
  (Images+Portable.swift:153-175).

### 4.3 Soundtrack, rows, previews
- **Soundtrack:** if there is one, `AudioExtractor.windows` runs over the same file, a second decode (Indexer.swift:453-462).
- **Rows** (Indexer.swift:706-728):
  - one `frame` segment per kept frame: modality image, budget 70, `loc = start`, `loc_end = end`;
  - one `audio` segment per window;
  - a failed vector → the segment stays without it.
- **Info:** `duration` (`%.1f`), `frames`, `sound_windows`. Note "F frames, W sound windows, S s".
- **Neither frames nor sound** → `skipped` "no frames or sound".
- **Preview frame** at `loc` seconds:
  - A: zero tolerance (Media+Apple.swift:99-108).
  - P (Media+Portable.swift:169-189):
    - seek before input, `-frames:v 1`, `scale='min(iw,px)':'min(ih,px)':force_original_aspect_ratio=decrease`,
      `-q:v 3`;
    - an MPEG-TS seeks to 12 s before the moment and decodes forward;
    - if nothing is written, it decodes from the start to the moment;
    - with still nothing: "no frame at S s".
- **Fixture:** Tests/DigUpKitTests/Videos/shots.ts, three 4 s shots. Frames come in order R, G, B, each inside its shot,
  and previews at 1.0/5.0/6.5/9.0/11.5 s show R/G/G/B/B (Tests/DigUpKitTests/VideoTests.swift:27-41).

## 5. Storage, fingerprint and failures (Swift)

- **Schema** (IndexStore.swift:109-141):
  - `segments(kind, modality, loc REAL, loc_end REAL, excerpt, vec)`, one row per segment;
  - `files.info` JSON;
  - every file also has a `name` segment.
- **Segment kinds:** `image`, `ocr`, `frame`, `audio` (Model.swift:17-28).
- **Modalities:** `none text image audio` (Model.swift:32-34).
- **Fingerprint:** `"{model}@{rev7} {runtime} {dtype} | photo140 shot280 page280 frame70/3.0s audio30.0/25.0s"`
  (Model.swift:80-85; Worker.swift:25).
  - runtime `llama.cpp-vectors1`, dtype `text-q8_0+mmproj-q8_0`; `vectorVersion = 1` (LlamaEmbedder.swift:22, 28-31).
  - A different fingerprint empties the index and embeds everything again (Indexer.swift:296-307).
- **Errors:**
  - A file's read error → `failed` "unreadable: …". `tooSmall` → `skipped` (Indexer.swift:416-428, 466-480).
  - A worker error stops the run, and the file stays pending (Indexer.swift:515-518).
  - P with no ffmpeg → `failed` "unreadable: ffmpeg isn't installed (audio and video need it)" (Media+Portable.swift:25).
- **Out of process:** `digup worker` is the same model as a JSON-lines process.
  - Requests: `{"op":"image","inputs":[paths],"budget":n}` and `{"op":"audio","inputs":[…]}`.
  - Replies: base64 f32 vectors, zeros and an error per failed input (Sources/digup/WorkerService.swift:22-53).

## 6. Search (Swift)

- **Centring by modality** (Searcher.swift:325-359):
  1. Each cosine has its modality's mean taken off. A modality with fewer than 20 vectors takes the mean of all.
  2. The result is divided by the standard deviation of all the centred values, floored at 0.02.

  Text vectors score higher than picture or sound vectors for the same topic (0.75-0.86 against 0.67-0.78,
  Model.swift:30-31).
- **Kind hints** (Searcher.swift:416-437): "screenshot", "photo", "video", "podcast" and so on, and their Bengali and
  Arabic words.
  - The hinted kind gets +1 (:186). A Bengali hint also matches as the start of a longer word.
  - The kind words are also stopwords (:370-380), so they are not searched as words.
- **Pictures borrow their words:** a hit on a segment with no place and no text (a screenshot's `image`) may show the
  matched words of its OCR row as the snippet (:227-239).
- **Where a hit points:** a frame or sound hit points at `loc` seconds (Searcher.swift:13).
  - Evals match `path@a-b` as `a ≤ loc ≤ b` for these segments (scripts/eval.py:9-12).
  - The shell asks for a preview at `hit.loc ?? 0.5` for video and with no place for pictures (shell/ui/results.js:276-281).
  - It shows jpg, jpeg, png, gif, webp and bmp as they are, and asks the helper for anything else (results.js:16-17).

## 7. What the shell still asks of the Swift engine

- **`render`** for pictures and video, and for PDFs when Swift owns them (shell/src-tauri/src/searchers.rs:151-158). In
  Swift (Sources/digup/SearchService.swift:266-281; PreviewImages.swift:11-25):
  - pixels are clamped to 32 to 2048, 1024 by default;
  - one render thread per request, under a slot semaphore;
  - previews are kept in `<index>/previews` until the next start.
  - A picture is `prepare(maxPixel: pixels, minSide: 0, png: false)`; a video is `frame(at:)`.
- **`estimate`** (setup; shell/src-tauri/src/main.rs:499-520). It uses Swift's `Costs` (Estimator.swift:7-16):
  - image 0.12 s, screenshot 0.32 s, audio 0.0089 s per second, video 0.019 s per second;
  - durations from Spotlight on A (Files+Apple.swift:114-129), ffprobe on P.
  - The Rust `estimate` is a flat 0.31 s a file (rust/crates/app/src/oneshot.rs:314-324).
- **`speed --model`**: Linux and Windows only (main.rs:3586; DECISIONS row 17). It times a text, a picture at 140 and a 30 s
  window against the M4 Pro (Sources/digup/ModelSpeed.swift:8-11). The Mac's check is Metal plus Vision, with no model
  (Platform/Apple/Speed+Apple.swift:10-14), and the shell does not run it.
- **`text`** for Swift's segments, such as a screenshot's OCR (searchers.rs:141-150).
- **Tests that read Swift sources:**
  - shell/src-tauri/src/engines.rs:459 reads `Rules.swift`'s `docExtensions`;
  - models.rs:822 reads `ModelFiles.swift`'s pins.
- **Copying a file to the clipboard** is not done by the shell on the Mac. The SwiftUI app does it
  (shell/src-tauri/src/clipboard.rs:74-77).

## 8. Behaviour and bugs (reproduce, or list as an intended difference)

Rust follows **P** where it decodes, since P is the ffmpeg path this plan decodes with. It follows **A** where nothing decodes
(rules, OCR, rows, search). It is judged against **A**, the only Swift that runs on this Mac (§10).

1. P enlarges videos smaller than 1024 px to 1024 before embedding (Media+Portable.swift:142). Reproduced; making it
   shrink-only is a separate change with evals.
2. P decodes every frame of a video to sample one every 3 s, then decodes the file again for its sound
   (Media+Portable.swift:136-143; Indexer.swift:458-461). Reproduced first. The cost is measured in M6 (§9.5).
3. The hash compares with the last frame kept, so a slow pan can drift past the 4 bits one frame at a time.
4. A frame P cannot load is kept without its hash.
5. Frame times are nominal on P and actual on A.
6. The dataset rule removes every media kind of a folder once one kind trips it (Crawler.swift:197-199).
7. OCR on A reads the stored picture, with no EXIF orientation (Extractors+Apple.swift:67-70, 107-109).
8. `width` and `height` are as stored, except on P for pictures read through ffmpeg, where they are as shown
   (Images+Portable.swift:30-31). Rust stores them as stored (A).
9. A picture's vector error fails the file; a frame's or window's leaves a segment with no vector, and the file `done`.
10. The audio skip's stored detail ("silent or shorter than 2 s") differs from its event note ("silent or too short").
11. Pictures, and video frames on A, go through a lossy JPEG before the model; screenshots through PNG.
12. On A, an SVG is drawn by AppKit and RAW is read by ImageIO. On P, RAW fails with a note and SVG is not listed at all.
13. On A, every extension the type system calls image, audio or movie is read. On P, only the lists of §1.
14. A file that turns from a photo into a screenshot (moved into a "Screenshots" folder) is read again whole.

## 9. The target design in Rust

### 9.1 Processes

```
 shell
   └─► search-anything-engine index-service        ≤ 400 MB with everything below except the media worker
         │ words stage (no model)                   meaning stage
         ├─► ffprobe / ffmpeg  (one per file or job, capped, killed)
         ├─► search-anything-pdf ocr  (Mac: Vision on a screenshot, the pixels piped from ffmpeg)
         ├─► text encoder (in process)  ─┐ never both
         └─► search-anything-engine embed-media ─┘ the media worker: full model, exempt, ~870 MB
```

The search service is unchanged. Its query encoder is the text model only (DECISIONS: `for_queries`, context 512). A search
while media is being embedded costs both processes, the searcher's and the worker's.

### 9.2 mtmd bindings (`llama-sys`, `llama`)
- **`llama-sys`:** `wrapper.h` gains `mtmd.h`. The allowlist (build.rs:10-56) gains:
  - `mtmd_context_params_default`, `mtmd_init_from_file`, `mtmd_free`;
  - `mtmd_support_vision`, `mtmd_support_audio`, `mtmd_get_audio_sample_rate`, `mtmd_default_marker`;
  - `mtmd_bitmap_init`, `mtmd_bitmap_init_from_audio`, `mtmd_bitmap_free`;
  - `mtmd_input_chunks_init`, `_free`, `_size`, `_get`;
  - `mtmd_input_chunk_get_type`, `_get_tokens_text`, `_get_n_tokens`;
  - `mtmd_tokenize`, `mtmd_encode_chunk`, `mtmd_get_output_embd`, `mtmd_log_set`;
  - `llama_batch_ext_add_embd`, `llama_model_n_embd_inp`.

  **No `mtmd_helper_*`:** the worker is never handed a file, so stb and miniaudio's file readers are not reachable (§9.4).
  - Linux and Windows already link `mtmd` (build.rs:114-121).
- **`llama`:** a `MediaEncoder` owns the model, the context, the batch and the mtmd context.
  - Each has one owner. None is `Send` or `Sync`, and there is no `unsafe impl` (AGENTS.md).
  - Every `unsafe` block is in `llama` with a true `// SAFETY:` comment, and the auditor reads it.
  - What each call is checked against:
    - bitmap sizes: `nx·ny·3` bytes;
    - the sample count, at most 30 s × rate;
    - the chunk count, and the encoder's row count × `n_embd_inp` before the rows are read;
    - `mtmd_tokenize`'s status;
    - the batch index from `add_embd`, never negative (Swift's `place`).
  - **Abort risks to close** (as in the text audit): a bitmap of 0 × N, a budget outside the list, audio of 0 samples,
    a batch past `n_ctx`. Each is refused in Rust before the call. The largest input is 1120 picture tokens or about 750
    sound tokens, under 2048 (LlamaEmbedder.swift:60-61).

### 9.3 The media encoder
```rust
pub enum Budget { T70, T140, T280, T560, T1120 }
impl MediaEncoder {
    pub fn open(text: &Path, mmproj: &Path, options: &MediaOptions) -> Result<MediaEncoder, Error>; // warms up twice
    pub fn embed_picture(&mut self, rgb: &[u8], width: u32, height: u32, budget: Budget) -> Result<Vector, Error>;
    pub fn embed_sound(&mut self, samples: &[f32]) -> Result<Vector, Error>; // cut to 30 s at the model's rate
    pub fn sample_rate(&self) -> u32;
}
```
- **ImageSizing** is ported in safe Rust (`targetSize` and Pillow's bicubic), bugs included, and tested against
  Tests/LlamaRuntimeTests/ImageSizingTests.swift's cases bit for bit.
- **The options are Swift's** (§2.3): context 2048, 16 sequences, ubatch = context (BASELINE §2: less aborts), mean
  pooling, flash attention auto.
- **Its thread count** is the governor's, on every system. On the Mac it applies too, as for the text encoder
  (DECISIONS, intended differences).
- **One input per `llama_process`**, as Swift does. Several inputs per call is a later change, measured against the vector
  floor.

### 9.4 The media worker
- **The program:** `search-anything-engine embed-media --models <dir> --threads N`. It is a mode of the engine, like
  `extract`. There is no new signed binary, and it gets no entitlements: Metal needs none (package-mac.sh:109).
- **Protocol:** binary frames on stdin and stdout, a 5-byte header (type, length) like `docworker`'s. Frames are read into
  a buffer of exactly their length.

  | Frame | Content | Size bound |
  |---|---|---|
  | worker `R` (ready) | the vector source, the sample rate | |
  | `P` picture | width u32, height u32, budget u16, RGB | at most 1536 × 1536 × 3 bytes (§9.15) |
  | `A` sound | u32 count, f32 little-endian samples | at most 30 s |
  | `Q` | quit | |
  | answer `V` | 768 f32 and the busy microseconds of `llama_process` | |
  | answer `E` | the input's error, ≤ 300 bytes (Swift's cut) | |

  - Swift's JSON protocol (§5) was not reused: base64 of floats and paths to files are what the raw frames avoid.
- **Lifecycle,** owned by the indexer:
  1. **Start** only when all of these hold:
     - media vectors are owed (§9.7);
     - the text half and the pictures half are both chosen and here (DECISIONS row 17);
     - the governor says Go for backlog work (hours, Low Power, battery, heat);
     - **the text encoder has been let go.** The text encoder is not loaded again until the worker has exited and been
       reaped.
  2. **Ready** within 60 s (**proposed**), or it is killed and the media stage rests until the next sync.
  3. **Each request** waits for the governor's Go at the graphics share. The worker's busy time is charged as the text
     encoder's is (`process_time`), and the rest is slept by the indexer, so the shares of ARCHITECTURE "Limits" hold for
     the worker too.
  4. **Quit** (`Q`, then a kill after 5 s, **proposed**) when:
     - nothing media is owed;
     - the governor says wait (the model is not kept through a wait: ARCHITECTURE "Waiting");
     - a stop arrives;
     - a fresh file has text to embed. Fresh files go first (DECISIONS, intended differences). The request under way
       finishes first: at most one input, a fraction of a second on Metal (ModelSpeed.swift:11).
  5. **Parent death:** the worker exits on end of input and follows its parent as the other helpers do.
- **Order:** text meaning before media meaning. Within media, screenshot, picture, sound, video (`kind_rank`), newest
  first, fresh first.
  - Swift ran screenshots and pictures before PDFs with one model. Here a switch of encoders costs a model load, so
    the media stage runs until its queue is empty unless fresh text preempts it. This is an intended difference.
- **Batching:** the read and commit unit is Swift's: 8 pictures of one kind, or one sound or video file. Requests carry
  one input each, and the next job is decoded while this one is embedded (Indexer.swift:221-248).
- **Memory cap:** the indexer polls the worker's footprint every 100 ms (**proposed**; the model's memory does not grow
  with the input) and kills it over **1,024 MiB on Metal (proposed)**. That is 16% over the 882 MB Swift's whole model
  peaked at (BASELINE "Memory"). The figure on a processor-only machine is open question 1.
- **Supervision and verdicts:**
  - **A kill at the cap is never the input's fault:** a budget fixes the token count, so memory does not follow the
    content. The worker is started again once. A second kill in a row ends the media stage for this run, said once.
  - **A worker that dies by a signal during an input** gets the input again in a fresh worker. If it dies on the same
    input twice, that input gets Swift's per-input failure (§8 item 9): a picture's file fails "the media encoder
    stopped"; a frame or window is stored without a vector.
  - **Restarts that make no progress** back off as the supervisor does (5, 10, 20 … 300 s; DECISIONS, intended
    differences).
- **Basic mode** (the pictures half off): the media words are still written (names, OCR, info, §9.7). Media vectors stay
  owed and are caught up when the half arrives. This is better than today, where no picture is indexed without the
  pictures half (DECISIONS row 17).

### 9.5 Decoding with ffmpeg
- **Finding it:** `ffmpeg` and `ffprobe` are looked for beside the engine, or in the folder given by `--ffmpeg <dir>` in a
  dev run. **Never on PATH, unlike Swift P** (Media+Portable.swift:10-20): another build decodes differently (Swift's own
  note: 6.1 reads no HEIC, Images+Portable.swift:46-47), and it may be GPL or networked.
- **Started:**
  - as a child of the indexer, at utility QoS (to check in M3 that a `taskpolicy -c` clamp reaches the children);
  - with `-nostdin -v error -threads T -filter_threads T`, where T is the governor's thread count;
  - with `-protocol_whitelist file,pipe` (the build has no network: `--disable-network`, build-ffmpeg.sh:57-59);
  - with the input as `file:/dev/fd/3`, the open file inherited, on macOS and Linux. On Windows it is `file:<path>`,
    found again by size, modification time, change time, inode and device afterwards (rust/DECISIONS.md:117).
  - The `file:` prefix stops a name from being read as a protocol or an option.
- **The commands** keep Swift P's filters, but output goes down a pipe, never to temporary files:
  - **Probe:** `ffprobe -v error -show_entries stream=codec_type,width,height:stream_side_data=rotation:format=duration
    -of json <in>` gives the streams, the stored size and the duration.
  - **Picture:** `ffmpeg … -i <in> -frames:v 1 -vf "scale='min(iw,S)':'min(ih,S)':force_original_aspect_ratio=decrease"
    -pix_fmt rgb24 -c:v ppm -f image2pipe pipe:1`, with S = 1024 or 1536. That is the first resize of §2.1, turned by the
    file's orientation (ffmpeg ≥ 8.1, Images+Portable.swift:45-48). The pinned build is 9.0.2 (build-ffmpeg.sh:11), and
    M3 checks it on the fixtures of §2.1.
  - **Screenshot for OCR:** the same at full size, with no scale.
  - **Frames:** P's filter exactly (§4.1), with `-pix_fmt rgb24 -c:v ppm -f image2pipe pipe:1`. PPM frames are
    self-describing, so the indexer splits the stream by their headers.
  - **Sound:** P's command exactly (§3), `-f s16le pipe:1`.
  - **Preview:** P's `frame(at:)` commands (§4.3) and the picture command at the asked size, `-c:v mjpeg -q:v 3 -f
    image2pipe pipe:1` (JPEG straight from ffmpeg, as P writes it).
- **Bounds while reading** (each in §9.15):
  - a PPM header is checked against the size limit before its pixels are read;
  - frames are counted against 1,200;
  - sound is cut into windows as it streams: one window in memory, as Swift;
  - stderr is kept to 4 KiB for the log.
- **Verdicts,** by the rules of rust/DECISIONS.md:114 (the file's fault, or the machine's):
  - **Failed, with Swift's words:**
    - ffmpeg exits non-zero → "unreadable: can't decode image" for pictures, "unreadable: ffmpeg failed (N)" for sound
      and video (Images+Portable.swift:57-61; Media+Portable.swift:41-43);
    - killed by its processor time → "took more than N seconds to read";
    - killed at the whole memory cap → "needed more than N MB to read";
    - a crash signal → "the reader stopped".
  - **Pending, with the reason as a note:** killed by the clock, killed below the cap, a signal that was not ours, or no
    program.
  - **A missing ffmpeg is never a verdict on the file:** the file waits, "the media decoder is not installed", as a
    missing PDFium does (rust/DECISIONS.md:122). Swift P failed it.
- **Cost:** every frame is decoded in software, where AVFoundation on the Mac seeks near each time and may use the
  hardware decoder. Processor seconds per second of video are measured in M6 on `bench_45s.mp4` (make_media.sh) and on a
  1080p and a 4K H.264/HEVC sample that are not the person's.
  - If the cost weighs on the computer (ARCHITECTURE "Processor"), keyframe sampling (`-skip_frame nokey`) or one seek
    per sample is a separate change with the video-moment evals before and after.
  - VideoToolbox stays off (`--disable-autodetect`), so pixels are the same on every system.

### 9.6 Picture decoding: ffmpeg for everything (decision)
- **Chosen:** ffmpeg decodes every picture, for the model, for OCR and for previews. No image crate goes into the indexer
  or the worker.
- **Why:**
  - A full-size decode is large: a 48 MP photo is 144 MB of RGB. ImageIO avoided that by decoding at thumbnail size;
    an in-process crate would put it inside the 400 MB indexer. As a child, it is capped and killed from outside, and a
    decoder bug costs one file.
  - HEIC, AVIF, TIFF and WebP need ffmpeg anyway (Images+Portable.swift:11-13).
  - One decoder means one set of fixtures and one behaviour on three systems.
  - Its cost is a process start per picture, measured in M3, against 0.12 s to embed a photo (Estimator.swift:8).
- **The exceptions are headers, not pixels:**
  - EXIF DateTimeOriginal and orientation come from a safe-Rust port of EXIF.swift, with its bounds: 64 KB reads, and
    offsets checked inside the file (Platform/Portable/EXIF.swift:208-260). It matches A's ImageIO field.
- **The build gains what P read through stb:** the gif demuxer and decoder, pnm (ppm, pgm, pbm, pam), targa and psd, each
  confirmed by a fixture and by configure's "did not match anything" guard (build-ffmpeg.sh:64-65). It also gains the
  ppm encoder (already there) and `mjpeg` for previews (already there).
- **RAW and SVG** are not decoded (open question 2).

### 9.7 Words first, then meaning, for media
- **The words stage, with no model and governed as reading:**
  - **picture/screenshot:**
    - hash, probe and EXIF;
    - long side < 256 → `skipped` "small image W×H";
    - on the Mac, a screenshot's OCR (§9.10) becomes one stretch: segment `ocr`, modality none, no vector, its text in the
      keyword index;
    - the content gets its info, and a `media_owed` row.
  - **sound:**
    - probe;
    - no audio stream → `skipped` "silent or shorter than 2 s";
    - else the content with `duration`, and `media_owed`.
  - **video:**
    - probe;
    - neither stream → `skipped` "no frames or sound";
    - else as sound.
- **Content variants** carry what changes the vectors: `image:media1`, `screenshot:media1`, `audio:media1`,
  `video:media1`. The same bytes as a photo and as a screenshot are two contents, since the budgets differ.
- **The meaning stage** (the worker loaded):
  1. Take `media_owed` contents in the order of §9.4.
  2. Open a file that points at the content, the first that opens and is unchanged (identity as in §9.5). A file that
     changed is pending again, and its debt stays.
  3. Decode and embed.
  4. In **one transaction:** the media stretches, with their vectors (picture: one `image` stretch; video: `frame` then
     `audio` stretches; sound: `audio` stretches), the info completed (`frames`, `sound_windows`, a duration from the
     samples when the probe had none), and the `media_owed` row deleted.
  - A picture whose vector failed deletes its content, words included. Its files fail with the error. This is Swift's
    outcome, by the Rust rule that a refused content goes whole (ARCHITECTURE "What owes a vector").
  - Silence gives `skipped` "silent or shorter than 2 s" for the files of that content.
- **A stop mid-file stores nothing of that file.** It is decoded again next time, as one transaction per file
  (rust/DECISIONS.md:125).
- **A folder is done** when nothing is pending, nothing is `owed` and nothing is `media_owed`.

### 9.8 The store: schema 3
One migration step, 2 → 3, in one transaction on the writer's open (the 1 → 2 step's pattern, schema.rs:198-222):
```sql
ALTER TABLE stretches ADD COLUMN modality INTEGER NOT NULL DEFAULT 1; -- 0 none, 1 text, 2 image, 3 audio (Swift's Modality)
ALTER TABLE stretches ADD COLUMN segment TEXT;  -- image | ocr | frame | audio; NULL: what the content's variant says, as today
ALTER TABLE stretches ADD COLUMN loc REAL;      -- seconds into the file (frame, audio); NULL otherwise
ALTER TABLE stretches ADD COLUMN loc_end REAL;
ALTER TABLE contents ADD COLUMN info TEXT;      -- JSON, sorted keys: width height taken ocr_chars duration frames sound_windows
CREATE TABLE media_owed(content INTEGER PRIMARY KEY) WITHOUT ROWID;
CREATE TRIGGER media_owed_with_content AFTER DELETE ON contents BEGIN DELETE FROM media_owed WHERE content = old.id; END;
PRAGMA user_version = 3;
```
- **Cost:** `ADD COLUMN` with a constant default does not rewrite the table. M2 measures the step on an index of 300,000
  stretches and kills it at random points, as the store's kill tests do.
- **The `info` column is on contents,** not on files: width, duration and the rest are the bytes', and copies share them.
- **Media stretches use `first_line = last_line = ordinal + 1`.** `first_line = 0` marks a description (schema.rs:51-58),
  and a sound window starting at 0 s must not look like one.
- **Description rows** have modality 1. They stay out of the scale by the existing rule (DECISIONS row 16).
- **Versions:**
  - An engine of version 2 refuses an index of version 3 (reader.rs:57-62), as with 1 → 2.
  - The text fingerprint does not change (identity.rs:11-19), so no text is read or embedded again.
- **The media fingerprint** lives in `meta` under `media`:
  `"mmproj-embeddinggemma-2-Q8_0.gguf rs-media1 photo140 shot280 frame70/3.0s audio30.0/25.0s"`.
  - A different value drops every media vector and re-owes every media content, while words and OCR are kept. The text
    index is never set aside for it.
  - `rs-media1` is bumped when the ffmpeg build, a filter or the resizer changes a reference vector (§10).

### 9.9 Search: centring by modality, hints, media hits
- **The snapshot** keeps one modality byte per vector row, read once when the snapshot is made (300 KB at 300,000 rows),
  as it keeps a bit per description row (DECISIONS row 16).
- **The scan** sums count, sum and sum of squares per modality (store/src/scan.rs:85-111, four times over).
- **`Scale`** takes each modality's mean by `query::modality_means`' rule: 20 or more vectors, else the mean of all.
  - The deviation of the centred values comes from those sums exactly: `Σ(c−c̄)²` with `c = s − mean_m`.
  - `cosine_at(z)` becomes one threshold per modality.
  - With every row text, the replies are byte for byte today's. That is tested.
- **Kind hints:** already in the ranking (search.rs:817). They take effect once files carry media kinds.
  - `merge.rs` gives Rust the media kinds it owns (shell/src-tauri/src/merge.rs:29-35).
- **A hit on media** has:
  - `segment`: `image`, `ocr`, `frame` or `audio`;
  - `loc` and `loc_end` in seconds for frames and windows, none for a picture;
  - `info` from the content (strings, as Swift);
  - Swift's snippet borrowing from the OCR row (Searcher.swift:227-239).
- **OCR rows** count towards the share of the query's words a file holds, as any stretch with words does.

### 9.10 Screenshots' OCR (Mac only)
- **The PDF reader gains a mode:** `search-anything-pdf ocr <ms>`. It already links Vision (pdf/src/ocr.rs) and is signed
  apart. The mode loads no PDFium.
- **The pixels never pass through the indexer:** ffmpeg's full-size PPM (§9.5) is piped straight into its stdin, and it
  answers one text frame.
- **Limits:**
  - input at most 8,192 px a side (**proposed**: covers a 6K display, 6016 × 3384);
  - text at most 1 MiB (**proposed**);
  - processor 10 s (**proposed**: Vision takes 0.1 to 0.24 s a screenshot, §2.2), clock 60 s (**proposed**);
  - memory: what the limit leaves after the indexer and ffmpeg. 128 MiB is set aside for Apple Vision (rust/DECISIONS.md:124).
- **Its output** is A's: full resolution, no orientation applied (§8 item 7).
- **Off the Mac,** a screenshot is found by its name and its picture (§2.2 P).

### 9.11 Previews (`render`)
- **The Rust search service answers `render`** for `kind: image|video` as it does for PDFs (rust/crates/app/src/pictures.rs):
  - ffmpeg's JPEG (§9.5) into `<index>/previews`;
  - the same bounds: 256 pictures, 64 MiB, a changed file drawn again, one render at a time;
  - 32 to 2048 px, 1024 by default;
  - processor 10 s and clock 15 s, as PDFs' `RENDER_CPU` and `RENDER_WALL` (rust/crates/app/src/docworker.rs:833-837);
  - memory 256 MiB (**proposed**: room for a 48 MP HEIC decode, measured in M7).
- **The shell** sends `render` for pictures and video to Rust when Rust owns them (searchers.rs:151-158).
- A web view still shows jpg, png, gif, webp and bmp itself (results.js:17).

### 9.12 `estimate` and `speed`
- **`estimate`:**
  - Swift's per-kind costs (Estimator.swift:7-16) and the arithmetic of `Estimator.estimate` for pictures, screenshots,
    sound and video, replacing the flat 0.31 s a file for those kinds.
  - Durations by ffprobe: at most 200 media files probed per estimate (**proposed**), the rest at the probed seconds per
    byte.
  - Spotlight is not used: an intended difference.
  - Measured costs per kind are kept beside the index, as Swift's `costs.json`.
- **`speed --model`** (Linux and Windows): a port of ModelSpeed through the media worker. The baseline is the M4 Pro's
  (ModelSpeed.swift:11), and "agree" is within 1.15× (:56).
  - The Mac runs no check, as today.
- **While this plan is parked** (ROADMAP §5 items F and G), with media still Swift's, and so no media worker and no
  ffmpeg in the Mac package:
  - `estimate` in Rust takes Swift's per-kind costs as they are. Its durations come from ffprobe where the package
    carries it (Linux, Windows). On the Mac no program reads a duration, so the choice is between Spotlight
    (`kMDItemDurationSeconds`, as Swift does, Files+Apple.swift:114-129) and leaving `estimate` with Swift there: an
    open question.
  - `speed` in Rust can time the text model only. A picture or a sound window needs the image and audio half, which
    stays with Swift's `digup speed --model`. Timing text alone, or keeping Swift's whole check, is an open question.

### 9.13 Packaging ffmpeg and signing
- **`scripts/build-ffmpeg.sh` runs on macOS:**
  - `shasum -a 256` where `sha256sum` is missing (:17, :25), and `sysctl -n hw.ncpu` for `nproc` (:66);
  - `MACOSX_DEPLOYMENT_TARGET=14.0`, the app's LSMinimumSystemVersion (package-mac.sh:99), for each architecture shipped;
  - the decoders of §9.6.

  The stamp includes the platform.
- **Mac:**
  - `ffmpeg` and `ffprobe` go into `Contents/MacOS/helper` beside the engine, stripped, and signed by `sign` with the
    hardened runtime and **no entitlements** (package-mac.sh:110-115).
    - They are static and load only system libraries, so library validation has nothing to refuse. The PDF reader
      needed `disable-library-validation` only because it loads PDFium, a library of our own with no Team ID
      (rust/DECISIONS.md:123). Running ffmpeg as a child loads nothing into our processes.
  - New checks in package-mac.sh:
    - neither ffmpeg program has entitlements;
    - `ffmpeg -version` from the bundle shows `--disable-network`, and neither `--enable-gpl` nor `--enable-nonfree`;
    - the bundled ffmpeg decodes Tests/DigUpKitTests/Pictures/pattern-o6.heic to a 240 × 400 PPM.
- **Linux and Windows** already carry the same build (package-linux.sh:29; package-windows.sh:29). The engine is now its
  user; once M9 is done, Swift no longer is.

### 9.14 Licence notices
- **notices.py's Mac branch returns before the ffmpeg sections** (notices.py:255-257). The Mac notices gain ffmpeg (LGPL
  2.1 text and the version line), dav1d (BSD-2) and zlib, as Linux and Windows have them.
- **Every notice says:**
  - where the exact source is: ffmpeg.org's tarball at `FFMPEG_VERSION`, with its SHA-256 in build-ffmpeg.sh;
  - that ffmpeg is a separate program, which can be replaced by a build of the person's own. LGPL's relinking intent is
    met by not linking it.
- **When Swift goes (M9),** its runtime's notices go too.

### 9.15 Limits

| What | Limit |
|---|---|
| Media worker memory | 1,024 MiB on Metal (**proposed**, §9.4); processor-only: open question 1 |
| Media worker start | ready within 60 s (**proposed**) |
| One request | one input: a picture ≤ 1536 × 1536 × 3 bytes after the first resize, a sound window ≤ 30 s × 16,000 samples; a frame ≤ 8 MiB |
| One input's time | 30 s on a GPU, 120 s processor-only, by the clock (**proposed**; 0.07 to 0.27 s on the M4 Pro, ModelSpeed.swift:11); past it the worker is killed, a machine verdict |
| Read and commit unit | 8 pictures of one kind (Swift); one sound or video file |
| Frames per video | 1,200 (Swift) |
| Sound windows per file | 4,096 less the file's frames: one commit holds 4,096 stretches (rust/DECISIONS.md:130); past it "the first N windows", an intended difference (a 28-hour recording) |
| ffmpeg memory | what the 400 MB limit leaves after the indexer, at most 256 MiB, polled every 10 ms as PDFs are (rust/DECISIONS.md:122); 256 MiB is to be confirmed on a 48 MP HEIC in M3 |
| ffmpeg processor time | picture 20 s; sound and video 30 s + 1 s per second of duration (**proposed**, M5 and M6 measure seconds per second) |
| ffmpeg clock | 5 minutes for a picture; for sound and video, ten times the processor limit (the worker paces the pipe) (**proposed**) |
| ffmpeg threads | the governor's thread count (2 by default) |
| ffmpeg stderr kept | 4 KiB |
| PPM header | width and height ≤ 8,192 (OCR) or ≤ the asked size + 1 (resized output) |
| OCR | 8,192 px a side, 1 MiB of text, processor 10 s, clock 60 s (**proposed**) |
| Previews | 256 pictures, 64 MiB, 32 to 2048 px, one at a time, processor 10 s, clock 15 s |
| `estimate` probes | 200 files (**proposed**) |

### 9.16 Intended differences (each to be listed in rust/DECISIONS.md when its slice lands)
- ffmpeg on the Mac in place of ImageIO, AppKit and AVFoundation, so pixels, frame times and resampling differ (§8 items
  5, 7, 11, 12).
- No lossy re-encode before the model: pictures and frames reach the worker as RGB, sound as f32.
- Media types by extension (§1 P lists) on every system; the Mac's type system is not asked.
- ffmpeg never from PATH; a missing ffmpeg leaves the file pending.
- Text meaning before media meaning.
- Media vectors re-owed by a media fingerprint, with no index set aside.
- Durations for `estimate` by ffprobe, sampled.
- Sound windows capped by the commit size.

## 10. Parity checks

- **The oracle:** A, the Swift engine this Mac runs (`swift build -c release --product digup`).
  - The input is the media of the testbed: `scripts/make-testbed.sh` → `synthetic/img`, `screenshots`, `audio`,
    `video`, and `traps/`. Nothing of `real/` is used.
  - It indexes a scratch index (`--index .dev/<name>`), and every segment (file, kind, modality, loc, loc_end, excerpt,
    OCR text), every file's info and every vector are dumped from its `index.sqlite`.
  - Behaviour Rust takes from P (§8) is checked against P's code and fixtures (Tests/DigUpKitTests/ImageTests.swift,
    VideoTests.swift, ImageSizingTests.swift), ported as Rust tests.
- **Vectors, tier 1, the encoder:** the same input pixels or samples into Rust and Swift.
  - The inputs are Reference/`screen.png`, `photo.jpg` (at 140 and 70) and `speech.wav`. PNG and WAV are decoded
    losslessly, so Rust's input is Swift's.
  - Required: cosine ≥ **0.999** against vectors.json, Swift's own agreement (ReferenceVectorTests.swift:18).
  - Expected for the lossless inputs: ≥ 0.99999, the text side's floor order (BASELINE §3). The measured minimum is
    written down.
  - The JPEG input goes through a Rust decoder in the test, so its figure carries that decoder's difference, reported
    apart.
  - A Rust reference file (`rs-media1`) is written from these, and any later change that moves a vector past 0.99999
    bumps `rs-media1` (§9.8).
- **Vectors, tier 2, the whole path:** from the file, Rust (ffmpeg) against Swift A (ImageIO, AVFoundation).
  - The decoders differ, so **no tolerance is set beforehand**.
  - Per picture, frame (matched by time) and window: min, 1st percentile and median cosine on the testbed, written
    down. The owner approves the floor, or it is not used.
  - Segments are compared as sets:
    - picture: width, height and taken equal; OCR text equal or with its differences listed;
    - sound: window count and `loc`/`loc_end` equal; RMS decisions equal or listed;
    - video: frames per shot, and each frame's time within one step of A's.
- **Evals:** `evals/synthetic.json` (37 queries) and `evals/multilingual.json` (48), by tag. Run with
  `scripts/eval.py` on the Rust index, and with `digup eval` on Swift's, on the same testbed.
  - Media tags:
    - synthetic: image 9, screenshot 6, audio 3, video-moment 2;
    - multilingual: bn-shot 2, ar-shot 2, bn-audio 1, ar-audio 1, bn→media 3, ar→media 3.
  - R@1, R@5 and MRR per tag and ALL, Swift against Rust, before the switch of M8.
  - A media tag lower than Swift's at R@1 is not shipped without the owner. Each query that moves is listed with its
    reason.
- **Memory,** measured with `/usr/bin/time -l` (peak footprint) and the indexer's sampled footprint over the whole
  testbed run:
  - the media worker's peak: Metal, and processor-only where it can be run;
  - the indexer's peak while the worker runs (must stay ≤ 400 MB with ffmpeg and OCR at their caps);
  - each ffmpeg and OCR child's peak;
  - the whole app once media is done: no worker left.

## 11. Slices

Each can be tested and audited on its own. Ownership by the shell moves only at M8. Until then the slices run through the
engine's command line on scratch folders. Common checks for every Rust slice:
`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` in `rust/` and in `shell/src-tauri`.
`$M` below stands for `--models "$HOME/Library/Application Support/DigUp/Models"` (read only).

- **M0. The oracle.**
  - Build the testbed. Index its media with Swift into `.dev/media-swift` and dump the segments, info and vectors there.
  - Run both evals with `digup eval`.
  - Accept: the dump exists, and the Swift R@1/R@5/MRR per media tag are recorded in this file.
- **M1. mtmd bindings and the media encoder (a).** §9.2, §9.3.
  - `cargo run --release -p llama --example media_reference -- $M --reference Tests/LlamaRuntimeTests/Reference` prints a
    cosine per name. Accept: all ≥ 0.999, lossless ≥ 0.99999 or the measured figure written down.
  - `cargo test -p llama` passes: sizing bit for bit against ImageSizingTests' cases, and refusals of 0-sized, unlisted
    budget and empty audio inputs.
  - Peak footprint of the example ≤ 1,024 MiB on Metal, with the number written in BASELINE.
  - The auditor reads every `unsafe` block.
- **M2. Store schema 3 and centring by modality (b).** §9.8, §9.9.
  - `cargo test -p store` passes, including migration 2 → 3 and kills during it (`integrity_check` ok, and either
    version 2 or a whole version 3).
  - Per-modality scale equals `query::meaning` on random data (a property test against the differential-tested
    function).
  - The search tests give byte-identical replies on a text-only index.
  - `scripts/eval.py` on the documents eval index gives the same ranks as before.
  - Migration time on 300,000 stretches written down.
- **M3. The media worker and pictures (c).** §9.4 to §9.7.
  - Crawl: P's lists, the screenshot rule, m4p, the ts sniff, datasets and the code-project exception, with Swift's rule
    tests ported (Tests/DigUpKitTests/RulesTests.swift, CrawlerTests.swift).
  - The build script on the Mac, with its decoders.
  - `search-anything-engine index --index .dev/media-rs $M <testbed>/synthetic/img <testbed>/traps`.
  - Accept:
    - ImageTests' fixtures: as shown, dates read, small pictures skipped, the HEIF extents case;
    - tier 2 written down for pictures;
    - tag image no lower than M0's;
    - indexer ≤ 400 MB, worker ≤ its cap;
    - a kill -9 of the worker mid-pass and of the indexer leaves an index that opens and catches up;
    - the text encoder and the worker never live at once (a test with a fake model, as DECISIONS row 16's).
- **M4. Screenshots and OCR (d).** §9.10.
  - Index `<testbed>/synthetic/screenshots` and the traps' screenshots.
  - Accept:
    - OCR text against M0's (equal, or each difference listed);
    - tags screenshot, bn-shot and ar-shot no lower;
    - off the Mac, no OCR and no failure;
    - OCR child within its limits.
- **M5. Sound (e).** §3, §9.5.
  - Index `<testbed>/synthetic/audio` and `make_media.sh`'s `audio_trunc` clips.
  - Accept:
    - windows (count, loc, loc_end) equal to M0's;
    - silence and the 2 s tail checked on made-up signals at RMS 0.0029/0.0031 and tails of 1.9/2.1 s;
    - tags audio, bn-audio and ar-audio no lower;
    - ffmpeg seconds per second of sound written down.
- **M6. Video (f).** §4, §9.5.
  - Index `<testbed>/synthetic/video`, the traps' MPEG-TS and Tests/DigUpKitTests/Videos/shots.ts.
  - Accept:
    - VideoTests' frames: R, G, B, each in its shot;
    - frames per shot and times within one step of M0's;
    - tag video-moment no lower;
    - processor seconds per second of video for 1080p and 4K written down, with a decision on §9.5's sampling change.
- **M7. render, estimate, speed (g).** §9.11, §9.12.
  - Accept:
    - `render` for image and video: VideoTests' previews (1.0 → R … 11.5 → B), a HEIC preview, the limits tested;
    - `estimate` for media folders within 25% of Swift's figure on the testbed (**proposed**), or the difference
      explained;
    - `speed --model` on Linux in CI, if a runner has the models, else by hand.
- **M8. Routing switch and defaults (h).**
  - Settings `picturesEngine` (photos and screenshots together, §1), `audioEngine` and `videoEngine`: `rust` or `swift`,
    as `documentsEngine` and `pdfEngine` are (engines.rs:21-67).
  - Swift's rows are hidden, not deleted, on a switch (rust/DECISIONS.md:120).
  - merge kinds; the basic-mode lines (DECISIONS row 17) say what each half brings.
  - Defaults to `rust` once M3 to M6 have passed their evals and the owner agrees.
  - Accept:
    - the ownership test of engines.rs:459 extended to the media lists;
    - the whole app run hidden on the testbed: one merged list, no Swift indexer started for media, footprints written
      down.
- **M9. Removing Swift (i).**
  - The SwiftUI app, `Sources/`, `Tests/`, `Package.swift`, and digup's build in package-*.sh and `.github/workflows`.
  - helper.rs's Swift commands (helper.rs:573) and searchers.rs' Swift routing.
  - The two tests that read Swift sources (engines.rs:459, models.rs:822) turn into fixed lists in Rust, each copied
    once from the Swift source with the date.
  - The Mac clipboard copy in the shell (clipboard.rs:74-77, through AppKit's pasteboard; `unsafe` only if no safe
    binding exists).
  - Swift's notices go.
  - The testbed scripts that run `swift` (scripts/testbed/*.swift) stay as Mac-only tools, or are ported, before the
    toolchain stops being needed.
  - Accept:
    - `rg -l "digup|Sources/" shell rust scripts .github` lists only the history notes kept on purpose;
    - packages build and their checks pass on Mac, Linux and Windows;
    - every eval of M0 to M8 still holds.

## 12. Open questions for the owner

1. **The worker's memory with no graphics chip.** On the processor alone, the text model already holds 540 MB instead of
   250 (BASELINE §4), so the whole model may well pass 870 MB. Should the exemption be "what the worker measures on that
   machine", or a fixed number above which media is not embedded there?
2. **Pictures ffmpeg cannot decode, which the Mac reads today:** RAW (ImageIO), SVG (AppKit) and other types the type
   system calls pictures (§8 items 12, 13). Leave them out, with a note? Or read them later in pure Rust, as a separate
   change: `resvg` for SVG, a RAW file's embedded JPEG preview?
3. **Scanned PDF pages.** Swift embeds them as pictures (`page_image`). The Rust PDF reader does not, for the memory
   limit (rust/DECISIONS.md:127). Now that a media worker exists, should it embed them too (budget 280, Indexer.swift:595)?
