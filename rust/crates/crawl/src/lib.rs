//! Which files the engine reads, and what changed since last time. It only ever reads the person's files.
//!
//! ```text
//! Config ──► Plan::new ──► plan.crawl(&cancel)        ──► Crawl (the files to read, what was left out and why)
//!                          plan.changes_for(paths, ..) ──► Delta (the same verdicts for a few paths, no full walk)
//!                          plan.count(limits, &cancel) ──► CountReport (for the settings page, no list of files)
//!            compare(known_files, &crawl) ──► ChangeSet { new, changed, moved, gone, unchanged }
//! ```
//!
//! # What it does
//!
//! - **Main folders** give plain text (`Config::main_types`); **code folders** give what `engine::kinds::classify_code`
//!   reads as code, less what the folder's settings leave out, in this order: folders left out, presets and patterns
//!   (`.gitignore` form, the app-wide list and the folder's own), what git ignores, the chosen file types, then size and "in the cloud".
//! - A walk never opens a file. A file is `lstat`ed only after its name says it is wanted (and `CACHEDIR.TAG` is read
//!   where it exists). `.ts` is never sniffed for video. macOS "not downloaded" files (`SF_DATALESS`) are left out
//!   from the `st_flags` the `lstat` gives, so nothing is downloaded.
//! - At most two threads (`ignore`'s parallel walker), no link followed, `git` never run, no global git config read.
//!   `.gitignore` files from the repository's top folder down apply, then `.git/info/exclude`. A repository inside
//!   another is read on its own terms (outer rules say nothing about it).
//! - Every skip has a reason and a count (`Crawl::skipped`, `skipped_folders`, per chosen folder in `Crawl::roots`).
//!
//! # The app-wide ignore list
//!
//! `Config::excluded_patterns` is a `.gitignore` kept in the app's settings: one line each, with comments, blank lines
//! (and CRLF or trailing spaces of pasted text), `!`, `**`, `/anchored` and a trailing `/`, the last matching line
//! winning. It applies to **every** chosen folder, main and code, and to all below; `/x` is relative to each chosen
//! folder. The order, later wins: the presets, this list, the code folder's own `excluded_patterns`. So a folder's list
//! can bring back with `!` what the app-wide list leaves out, and either can bring back what a preset leaves out.
//!
//! - What the lists leave out is never entered, whatever the `.gitignore` files in a repository say. A `!` line does
//!   **not** bring back what the repository's own `.gitignore` ignores: `respect_gitignore = false` is the switch for that.
//! - As in git, a file can't be brought back while a folder above it is left out (`docs/` then `!docs/keep.md`). The
//!   crate says so in [`Plan::problems`] and [`check_lines`] for a `!` line that names the folders above it without
//!   wildcards after a line that leaves one of them out (it does not look at presets).
//! - Its reason is `"your ignore list"` (the folder's own list stays `"excluded by pattern"`), in a crawl, a count and
//!   `explain`. A pattern added later makes the files it covers `gone` at the next [`compare`], never unavailable.
//! - [`check_lines`] gives a line's problems (number, text, why) and [`Plan::explain`] says which list and line decide
//!   about a path, for the settings page. A list has at most [`MAX_LINES`] lines (10,000); the rest are not used.
//!   A 1,000-line list costs nothing measurable on a 60,000-file walk: the lines are compiled once into one matcher.
//! - [`Plan::relevance`], [`Plan::changes_for`] and `count` use the same rules as the walk.
//!
//! # Overlapping folders
//!
//! A file belongs to the **deepest** chosen folder that holds it and is judged by that folder's rules only (the outer
//! walk does not enter an inner chosen folder). The same folder in both lists is a code folder; twice in one list, the
//! first counts. Swift gave each file to the first folder to find it, which comes to the same when the rules are equal.
//!
//! # A place that can't be read is not a place that is empty
//!
//! A missing or unreadable chosen folder, a subfolder that fails to list, a file that can't be looked at, and files on
//! a device the crawl did not see at all (a disk unmounted, its mount point left behind empty) are
//! [`Unavailable`]. [`compare`] keeps what was known there (`kept_unavailable`); a cancelled or cut-off crawl gives no
//! change set at all (`Incomplete`).
//!
//! More than 10,000 unreadable places in one chosen folder, folders below the depth limit ([`MAX_DEPTH`], reported as
//! [`Why::TooDeep`]) and more than 100,000 files in the cloud to remember make the places (or the whole chosen folder)
//! unavailable, never silently nothing. A file evicted to the cloud (macOS `SF_DATALESS`) is left out of a crawl but a
//! known one with the same size and modified time is kept by [`compare`] (`kept_in_cloud`).
//!
//! A network disk or a failing folder can also list nothing without an error. When a crawl would make more than half of
//! a chosen folder's known files (and over 50) gone, or a chosen folder with known files now has none, [`compare`]
//! returns them in `ChangeSet::suspicious` for that folder, not in `gone`. **The caller** keeps them in the index and
//! crawls again at least 60 seconds later; if that `ChangeSet` has the same folder in `suspicious`, or the person
//! changed the filters in between, it calls [`ChangeSet::confirm_suspicious`] and treats them as gone. (`changes_for`,
//! the watcher's, does not do this: it looks at folders, and a folder deleted is gone.)
//!
//! # Memory
//!
//! A kept file is a 40-byte entry plus its path stored once in one string: about 180 bytes a file measured, with the
//! vectors' growth slack (`FileList::bytes_held`). A change set names files by [`FileId`], so no path is copied for
//! new and changed files. The crawl stops at `Limits::max_files` (a million by default, about 180 MB) and says
//! `TooMany`. The git rules cache holds at most 16,384 folders.
//!
//! # Differences from Swift (`Crawler.swift`, `Rules.swift`)
//!
//! Intended (already listed in `rust/DECISIONS.md`): folders git ignores are not walked into and `git` is not run; a
//! file both tracked and ignored is not read; folder patterns and a list of file types.
//!
//! - Presets on by default that skip more than Swift (each can be switched off): generated code and bundled web
//!   libraries (patterns tightened to known shapes, so a person's own `bootstrap.ts` stays; among them `wwwroot/libs`,
//!   `wwwroot/plugins` and `plugins/<well-known library>`, called exactly that or with a `-` or `.` suffix, so a
//!   person's own `plugins/billing` stays), and the .NET folders
//!   rule: `bin`, `obj` and `packages` beside a `*.sln`, `*.slnx`, `*.csproj`, `*.vbproj`, `*.fsproj`, `*.sqlproj` or
//!   `packages.config` (part of build output; a `!bin/` of the person's undoes it). Off: `bin`/`packages`/`lib`
//!   elsewhere. The only folder names on by default that Swift does not skip are `jspm_packages` and `xcuserdata`.
//!   `presets::tests::defaults_on_differ_from_swift_only_where_listed` pins all of this.
//! - In a code folder `Acme.App`, `Acme.Plugin`, `Acme.Framework` and `X.Bundle` are .NET projects, not bundles: a folder
//!   with `app`, `framework`, `bundle`, `plugin`, `appex`, `xpc`, `kext`, `playground` or `pkg` as its extension is left out
//!   only if it looks like a bundle inside (`Contents/Info.plist`, or `Info.plist` or `Versions` at its top).
//!   Names no .NET project has (`xcodeproj`, `xcworkspace`, `xcarchive`, `dSYM`, `photoslibrary`, ...) and main folders keep
//!   the extension rule. Swift asks the system (`isPackage`, LaunchServices' package types), which goes by the
//!   extension alone, so it leaves `Acme.App` out.
//! - The .NET rule: `bin` beside a project file is left out only if it holds build output (a `Debug`, `Release`,
//!   platform or `net*` folder, or a `.dll`, `.exe` or `.pdb`), `packages` only if it looks like NuGet's
//!   (`repositories.config`, a `.nupkg`, or folders named `Name.1.2.3`), `obj` as before. One bounded read of the
//!   candidate (256 names; a `.nupkg` one level down in the first 4 folders), remembered. `bin/*.sh` and a JavaScript
//!   monorepo's `packages/` stay.
//! - A name with a version (`jquery-3.6.0.js`) is a library's only if the version ends the name (`name-1.2.3.js`,
//!   `.min.js`) or it starts with a well-known library; `lesson-1.2-intro.js` stays.
//! - A `.gitignore`'s byte order mark is skipped, and a pattern with a `[` that is never closed matches nothing, as in
//!   git (in the lists too: `check_lines` names it).
//! - A main folder is cut at `Limits::max_files` while its files are collected (files inside code projects count until
//!   the walk is over, so it can say `TooMany` a little early).
//! - Preset folder names match in exactly the case written (as Swift); the file patterns of generated code and bundled
//!   libraries match in any case (`X.Generated.cs` is the usual .NET spelling); the person's patterns follow the disk's
//!   case, as git.
//! - The global git ignore file (`~/.config/git/ignore`) is not read; Swift's git still reads it.
//! - A `.ts` file is code even if it is a video: the 600-byte sniff opens files, and a walk opens none.
//! - A chosen folder inside one it skips, or in another chosen folder, is walked whole (as Swift).
//! - The check for "link or special file", "in the cloud" and size comes after git and the patterns, so a link that git
//!   ignores counts as ignored by git. The skip counts per reason differ for that reason.
//! - A path that is not valid UTF-8 is left out and counted ("name isn't text"): the index stores text.
//! - "Changed" is a different size or modified time to the nanosecond, except under a millisecond apart on the same
//!   device and inode, which is unchanged (as Swift).
//! - A file in the cloud, a package folder and a `.git` file are decided as Swift does; the package list is Swift's
//!   portable one plus `dSYM`, `xcarchive` and `rtfd`.
//! - Main folders: a `.md` inside a project folder is left out ("inside a code project", as Swift's main index), but
//!   `count()` doesn't apply that rule.
//!
//! # For the watcher
//!
//! `plan.relevance().relevant(path)` answers "could a change here matter?" without a walk: conservative (true when
//! unsure, e.g. a path that is gone and could have been a folder), never false for what a crawl keeps, with a cache of
//! at most 16,384 folders. 10,000 paths took about 75 ms cold on `~/Source`.
//!
//! # The watcher (`shell/src-tauri/src/watcher.rs`, `CodeFilter`) disagrees where
//!
//! It knows nothing of presets, patterns or the list of types: a preset switched off still has its events dropped in
//! `build/`, `vendor/` and the rest of `CODE_SKIPPED_FOLDERS`, and a user pattern's files still start a sync. It
//! matches those names on the last path component too, so a *file* called `build` is dropped. It reads `.gitignore`
//! case-sensitively where this crate follows the disk. It never drops what the crawl keeps, with those presets off.
//! Its repository and `.gitignore` rules (deeper wins, `!` lines, exclude last, nested repositories, no global file,
//! the 64 KB cap) are the ones used here.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod changes;
mod config;
mod count;
mod files;
mod fsinfo;
mod gitrules;
mod lines;
mod plan;
mod presets;
mod relevance;
mod walk;

pub use changes::{ChangeSet, Delta, Incomplete, Known, Moved, Suspicious, compare};
pub use config::{
    CodeFolder, CodeTypes, Config, DOCUMENT_TYPES, Enhance, Limits, MAX_THREADS, PDF_TYPE,
    PLAIN_TEXT_TYPES,
};
pub use count::{CountLimits, CountReport, Removed, RootCount};
pub use files::{FileId, FileList, FileRef};
pub use fsinfo::is_dataless;
pub use lines::{
    Because, Explanation, LineProblem, LineProblemKind, MAX_LINES, Rule, RuleList, check_lines,
};
pub use plan::{Plan, Problem};
pub use presets::{ALL as ALL_PRESETS, Preset, PresetInfo, Presets, info as preset_info};
pub use relevance::Relevance;
pub use walk::{
    CANCEL_CHECK_EVERY, Completion, Counts, Crawl, MAX_DEPTH, RootReport, Unavailable, Why,
};

#[cfg(test)]
mod tests;
