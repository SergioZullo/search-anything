//! Which model downloads are wanted (DECISIONS 17), as the settings and the disk say. No threads and no files are touched
//! here: what the shell does with the answer (fetch, stop, hand to an engine, delete) is in `main.rs`.
//!
//! The rules, in one place:
//!
//! * **Never chosen** (the settings have no key): the two search halves count as on, which is what every version before the
//!   choice did (it fetched them at the first start), and the descriptions' model counts as on only when its file is already
//!   there or something that needs it is switched on. So an install that has its models goes on using them, an install that
//!   has none fetches what it always did, and a new install fetches the two search halves and not the 1.3 GB one.
//! * **Chosen** (`Some`): that is what is wanted. Nothing here ever deletes a file: a model switched off is not used, and
//!   its file stays until the delete command is given for it.
//! * **Needs**: the pictures half and the descriptions' model need the text half (`Pin::requires`): the descriptions' sentences
//!   are found by meaning, and Swift's engine loads both halves together. Switching one on switches what it needs on;
//!   switching one off switches what needs it off.
//! * **A switch never costs generated work.** The descriptions' own switches (`describeDocuments`, each folder's method
//!   descriptions) are the person's and stay as they are when the model is switched off. The engine is then given the model
//!   as not there (`Config::purpose_model: None`), which it treats as a model not downloaded yet: it waits and keeps the
//!   sentences it wrote. Handing it the levels off would make it delete them (`describe.rs`, "0. Off").

use crate::engines::Owners;
use crate::models::{pin, Id, TABLE};
use crate::settings::{DocumentsEngine, ModelChoices, PdfEngine, Settings};

/// What is wanted now, each model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wants {
    pub text: bool,
    pub media: bool,
    pub purpose: bool,
}

impl Wants {
    pub fn get(self, id: Id) -> bool {
        match id {
            Id::Text => self.text,
            Id::Media => self.media,
            Id::Purpose => self.purpose,
        }
    }
}

/// Which model files are in the models folder, whole (by size).
pub type OnDisk = Wants;

/// What is wanted: the person's choice, or for a choice never made the default (see the module). `dependents_want_purpose`: a
/// code folder has descriptions on, or documents are described.
pub fn wants(choices: &ModelChoices, on_disk: OnDisk, dependents_want_purpose: bool) -> Wants {
    let text = choices.text.unwrap_or(true);
    Wants {
        text,
        media: text && choices.media.unwrap_or(true),
        purpose: text && choices.purpose.unwrap_or(dependents_want_purpose || on_disk.purpose),
    }
}

/// What a switch changed: each model whose want changed, and what it became.
pub type Changes = Vec<(Id, bool)>;

/// Switches `id` on or off in the settings. On also switches on what it needs; off is derived for what needs it (see below).
/// Nothing else in the settings changes: what uses the descriptions' model stays as the person set it. Gives what changed, `id`
/// first.
pub fn turn(settings: &mut Settings, id: Id, on: bool, on_disk: OnDisk) -> Changes {
    let before = wants(&settings.models, on_disk, dependents_want_purpose(settings));
    settings.models.set(id, Some(on));
    if on {
        if let Some(needed) = pin(id).requires {
            // What it needs is on too: explicitly, so that it stays on if this one is switched off again.
            settings.models.set(needed, Some(true));
        }
    }
    // Off writes nothing for what needs it: `wants` derives it as off while the text half is, so switching the text half on
    // again brings back what was chosen for the pictures half and the descriptions' model before.
    let after = wants(&settings.models, on_disk, dependents_want_purpose(settings));
    changes(before, after)
}

fn changes(before: Wants, after: Wants) -> Changes {
    TABLE.iter().filter(|pin| before.get(pin.id) != after.get(pin.id)).map(|pin| (pin.id, after.get(pin.id))).collect()
}

/// Something that needs the descriptions' model is on.
pub fn dependents_want_purpose(settings: &Settings) -> bool {
    settings.describe_documents || settings.code_enhance.values().any(|on| on.structure && on.purpose)
}

/// Something that needs the descriptions' model was switched on: the model is wanted by it, and so is what it needs. A choice
/// to leave it off is dropped (the newer, more particular switch is the person's word), and one to have it on is left.
/// Gives what changed.
pub fn dependents_switched_on(settings: &mut Settings, on_disk: OnDisk) -> Changes {
    let before = wants(&settings.models, on_disk, false);
    if settings.models.purpose == Some(false) {
        settings.models.purpose = None;
    }
    settings.models.text = Some(true);
    let after = wants(&settings.models, on_disk, true);
    changes(before, after)
}

/// The types the Swift engine would read that nothing reads now, and the model that would bring them in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Left {
    /// The kinds of file, as the page says them.
    pub what: String,
    /// The model they need.
    pub needs: Id,
}

/// What the Swift engine owns, and so what is not indexed while it can't run: it loads both halves of the search model, so it
/// runs only with both wanted. Empty when it runs.
pub fn left_out(wants: Wants, owners: Owners) -> Vec<Left> {
    if wants.text && wants.media {
        return Vec::new();
    }
    let mut kinds = vec!["pictures", "sound", "video"];
    if owners.pdf == PdfEngine::Swift {
        kinds.push("PDF files");
    }
    if owners.documents == DocumentsEngine::Swift {
        kinds.push("Office files, web pages, rich text and .doc files");
    }
    let what = match kinds.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => kinds.concat(),
    };
    vec![Left { what, needs: Id::Media }]
}

// MARK: What the page is shown

/// What `start_search_download` does, as the halves that are chosen and missing say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Nothing to fetch (everything chosen is here, or nothing is chosen, or the folder is DigUp's and only read): a download
    /// that is running is stopped.
    Nothing,
    /// The one running is fetching just these: left alone, so that an unrelated change of choice doesn't cost it a restart.
    Keep,
    /// Fetch these, in order, starting afresh (the one running, if any, is stopped and resumes from its part).
    Start,
}

/// `missing`: the chosen halves that are not here. `running`: what the download that is running now was started for.
pub fn plan_search_download(missing: &[Id], borrowed: bool, running: Option<&[Id]>) -> Plan {
    if missing.is_empty() || borrowed {
        Plan::Nothing
    } else if running == Some(missing) {
        Plan::Keep
    } else {
        Plan::Start
    }
}

/// Where the search halves' download is (one thread fetches the chosen halves in order).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchProgress {
    /// The half being fetched, and the bytes of it so far.
    pub current: Option<(Id, u64)>,
    /// A half that gave up, and why.
    pub failed: Option<(Id, String)>,
    /// The transfer broke off and will be tried again: why.
    pub problem: Option<String>,
    /// The thread is behind another download (the descriptions' model's).
    pub waiting_for_turn: bool,
    /// The halves the running download was started to fetch (what `plan_search_download` compares with).
    pub target: Vec<Id>,
}

/// How a search half looks on the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    /// `none` (not downloaded), `queued`, `downloading`, `ready` (the file is here) or `failed`.
    pub state: &'static str,
    pub bytes: u64,
    pub why: Option<String>,
    pub problem: Option<String>,
}

/// One half's state. `running`: the download thread is alive.
pub fn shown_half(id: Id, present: bool, wanted: bool, running: bool, progress: &SearchProgress) -> Shown {
    let plain = |state| Shown { state, bytes: 0, why: None, problem: None };
    if present {
        return plain("ready");
    }
    if let Some((failed, why)) = &progress.failed {
        if *failed == id {
            return Shown { why: Some(why.clone()), ..plain("failed") };
        }
    }
    if let Some((current, bytes)) = progress.current {
        if current == id && !progress.waiting_for_turn {
            return Shown { bytes, problem: progress.problem.clone(), ..plain("downloading") };
        }
    }
    if wanted && running {
        return plain("queued");
    }
    plain("none")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crawl::Enhance;

    const NOTHING: OnDisk = Wants { text: false, media: false, purpose: false };
    const SEARCH_ONLY: OnDisk = Wants { text: true, media: true, purpose: false };
    const ALL: OnDisk = Wants { text: true, media: true, purpose: true };

    fn settings(json: &str) -> Settings {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn an_existing_install_with_its_models_goes_on_using_them_and_asks_for_nothing_new() {
        // A settings file from before the choice existed: no `models` key.
        let before = settings(r#"{"folders": ["/docs"], "setUp": true}"#);
        let want = wants(&before.models, ALL, dependents_want_purpose(&before));
        assert_eq!(want, Wants { text: true, media: true, purpose: true }, "the file that is there counts as chosen");
        let search_only = wants(&before.models, SEARCH_ONLY, false);
        assert_eq!(search_only, Wants { text: true, media: true, purpose: false }, "and one that is not there is not asked for");
    }

    #[test]
    fn an_existing_install_without_its_models_fetches_what_it_always_fetched() {
        let before = settings(r#"{"folders": ["/docs"], "setUp": true}"#);
        let want = wants(&before.models, NOTHING, false);
        assert_eq!(want, Wants { text: true, media: true, purpose: false }, "the two search halves, not the 1.3 GB model");
    }

    #[test]
    fn an_existing_install_that_describes_documents_wants_the_descriptions_model_before_it_is_there() {
        let before = settings(r#"{"describeDocuments": true}"#);
        assert!(wants(&before.models, SEARCH_ONLY, dependents_want_purpose(&before)).purpose);
    }

    #[test]
    fn a_new_install_wants_the_two_search_halves_and_not_the_descriptions_model() {
        let new = Settings::default();
        assert_eq!(wants(&new.models, NOTHING, dependents_want_purpose(&new)), Wants { text: true, media: true, purpose: false });
    }

    #[test]
    fn a_choice_is_what_is_wanted_whatever_is_on_disk() {
        let off = settings(r#"{"models": {"text": false}}"#);
        assert_eq!(wants(&off.models, ALL, true), Wants::default(), "off with the files there: not used, and everything that needs it is off too");
        let on = settings(r#"{"models": {"purpose": true}}"#);
        assert_eq!(wants(&on.models, NOTHING, false), Wants { text: true, media: true, purpose: true });
    }

    #[test]
    fn the_pictures_half_and_the_descriptions_need_the_text_half() {
        let no_text = settings(r#"{"models": {"text": false, "media": true, "purpose": true}}"#);
        assert_eq!(wants(&no_text.models, ALL, true), Wants::default());
    }

    #[test]
    fn a_settings_file_without_the_models_key_loads_and_is_not_given_one_when_saved_unchanged() {
        let before = settings(r#"{"folders": ["/docs"]}"#);
        assert_eq!(before.models, ModelChoices::default());
        assert!(!serde_json::to_string(&before).unwrap().contains(r#""text""#), "nothing is chosen on the person's behalf");
    }

    #[test]
    fn switching_a_model_off_changes_the_setting_and_never_a_file() {
        // `turn` only edits the settings; the file is deleted by the delete command alone (nothing in this module can).
        let mut now = Settings::default();
        let changes = turn(&mut now, Id::Media, false, ALL);
        assert_eq!(changes, vec![(Id::Media, false)]);
        assert_eq!(now.models, ModelChoices { media: Some(false), ..ModelChoices::default() });
    }

    #[test]
    fn switching_the_text_half_off_turns_off_what_needs_it_without_writing_it_and_back_on_restores_it() {
        let mut now = Settings { describe_documents: true, ..Settings::default() };
        now.code_enhance.insert("/code".into(), Enhance { structure: true, purpose: true });
        let changes = turn(&mut now, Id::Text, false, ALL);
        assert_eq!(changes, vec![(Id::Text, false), (Id::Media, false), (Id::Purpose, false)]);
        assert!(now.describe_documents, "the person's switch is theirs: the sentences already written are kept");
        assert_eq!(now.code_enhance["/code"], Enhance { structure: true, purpose: true });
        assert_eq!((now.models.media, now.models.purpose), (None, None), "nothing is written for what needs it");
        // Back on: the pictures half and the descriptions' model are what they were.
        let changes = turn(&mut now, Id::Text, true, NOTHING);
        assert_eq!(changes, vec![(Id::Text, true), (Id::Media, true), (Id::Purpose, true)]);
    }

    #[test]
    fn a_choice_made_before_the_text_half_went_off_comes_back_with_it() {
        let mut now = settings(r#"{"models": {"media": false, "purpose": true}}"#);
        turn(&mut now, Id::Text, false, NOTHING);
        assert_eq!((now.models.media, now.models.purpose), (Some(false), Some(true)));
        let changes = turn(&mut now, Id::Text, true, NOTHING);
        assert_eq!(changes, vec![(Id::Text, true), (Id::Purpose, true)], "the pictures half stays off as it was chosen");
    }

    #[test]
    fn switching_the_pictures_half_off_leaves_describing_documents_and_its_model_alone() {
        // Describing is on and its model is being fetched (not chosen either way, not on disk yet): the middle of a download.
        // Switching an unrelated model off must not touch it.
        let mut now = Settings { describe_documents: true, ..Settings::default() };
        let changes = turn(&mut now, Id::Media, false, SEARCH_ONLY);
        assert_eq!(changes, vec![(Id::Media, false)]);
        assert!(now.describe_documents);
        assert!(wants(&now.models, SEARCH_ONLY, dependents_want_purpose(&now)).purpose, "still wanted, still being fetched");
    }

    #[test]
    fn switching_the_descriptions_model_off_keeps_what_uses_it_as_it_was_and_the_text_half() {
        let mut now = Settings { describe_documents: true, ..Settings::default() };
        let changes = turn(&mut now, Id::Purpose, false, ALL);
        assert_eq!(changes, vec![(Id::Purpose, false)]);
        assert!(now.describe_documents, "so that what it wrote is kept, and describing goes on if the model is switched on again");
        let want = wants(&now.models, ALL, dependents_want_purpose(&now));
        assert!(want.text);
        assert!(!want.purpose, "an explicit off wins over what uses it");
    }

    #[test]
    fn switching_the_pictures_half_on_switches_the_text_half_on_and_says_so() {
        let mut now = settings(r#"{"models": {"text": false}}"#);
        let changes = turn(&mut now, Id::Media, true, NOTHING);
        assert_eq!(changes, vec![(Id::Text, true), (Id::Media, true)]);
    }

    #[test]
    fn describing_documents_on_with_the_descriptions_model_off_turns_it_on_and_the_text_half_with_it() {
        let mut now = settings(r#"{"models": {"text": false, "purpose": false}}"#);
        now.describe_documents = true;
        let changes = dependents_switched_on(&mut now, NOTHING);
        assert_eq!(changes, vec![(Id::Text, true), (Id::Media, true), (Id::Purpose, true)]);
        // Switched off again, the model is not kept as if it had been chosen: nothing wants it.
        now.describe_documents = false;
        assert!(!wants(&now.models, NOTHING, dependents_want_purpose(&now)).purpose);
    }

    #[test]
    fn with_either_half_off_the_swift_engine_cannot_run_and_what_it_owns_is_listed() {
        let owners = Owners::default();
        let both = Wants { text: true, media: true, purpose: false };
        assert!(left_out(both, owners).is_empty());
        for wants in [Wants { text: true, media: false, purpose: false }, Wants::default()] {
            let left = left_out(wants, owners);
            assert_eq!(left, vec![Left { what: "pictures, sound and video".into(), needs: Id::Media }]);
        }
    }

    #[test]
    fn the_list_follows_who_reads_pdfs_and_documents() {
        let off = Wants { text: true, media: false, purpose: false };
        let rust_pdf = Owners { documents: DocumentsEngine::Rust, pdf: PdfEngine::Rust };
        assert_eq!(left_out(off, rust_pdf)[0].what, "pictures, sound and video", "the default: PDFs are not left out");
        let swift_pdf = Owners { documents: DocumentsEngine::Rust, pdf: PdfEngine::Swift };
        assert_eq!(left_out(off, swift_pdf)[0].what, "pictures, sound, video and PDF files");
        let swift_all = Owners { documents: DocumentsEngine::Swift, pdf: PdfEngine::Swift };
        assert!(left_out(off, swift_all)[0].what.ends_with("PDF files and Office files, web pages, rich text and .doc files"));
        // `.doc` is left out only while the Swift engine owns documents: with the Rust engine it needs no model.
        assert!(!left_out(off, rust_pdf)[0].what.contains(".doc"));
        let swift_documents = Owners { documents: DocumentsEngine::Swift, pdf: PdfEngine::Rust };
        assert_eq!(left_out(off, swift_documents)[0].what, "pictures, sound, video and Office files, web pages, rich text and .doc files");
    }

    #[test]
    fn a_half_is_shown_by_where_it_is_in_the_download() {
        let idle = SearchProgress::default();
        assert_eq!(shown_half(Id::Text, true, true, false, &idle).state, "ready");
        assert_eq!(shown_half(Id::Text, false, false, false, &idle).state, "none");
        assert_eq!(shown_half(Id::Text, false, true, false, &idle).state, "none", "wanted, and nothing is fetching it (stopped)");
        assert_eq!(shown_half(Id::Media, false, true, true, &idle).state, "queued");
        let going = SearchProgress { current: Some((Id::Text, 5)), problem: Some("no network".into()), ..SearchProgress::default() };
        let text = shown_half(Id::Text, false, true, true, &going);
        assert_eq!((text.state, text.bytes, text.problem.as_deref()), ("downloading", 5, Some("no network")));
        assert_eq!(shown_half(Id::Media, false, true, true, &going).state, "queued", "the other half waits its turn");
        let behind = SearchProgress { waiting_for_turn: true, current: Some((Id::Text, 0)), ..SearchProgress::default() };
        assert_eq!(shown_half(Id::Text, false, true, true, &behind).state, "queued", "behind the descriptions' download");
        let failed = SearchProgress { failed: Some((Id::Media, "disk full".into())), ..SearchProgress::default() };
        assert_eq!(shown_half(Id::Media, false, true, false, &failed).why.as_deref(), Some("disk full"));
        assert_eq!(shown_half(Id::Media, true, true, false, &failed).state, "ready", "a file that is there is not a failure");
    }

    #[test]
    fn a_running_download_is_left_alone_when_an_unrelated_choice_changes() {
        let both = [Id::Text, Id::Media];
        assert_eq!(plan_search_download(&both, false, Some(&both)), Plan::Keep);
        assert_eq!(plan_search_download(&both, false, None), Plan::Start, "nothing running");
        assert_eq!(plan_search_download(&[Id::Text], false, Some(&both)), Plan::Start, "its own want changed");
        assert_eq!(plan_search_download(&[], false, Some(&both)), Plan::Nothing, "everything it was fetching is no longer wanted");
        assert_eq!(plan_search_download(&both, true, None), Plan::Nothing, "DigUp's folder is only read");
    }
}
