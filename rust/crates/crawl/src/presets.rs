//! Presets: named lists of folders and files code search leaves out, each switched on or off per code folder.
//!
//! Every entry is a pattern in `.gitignore` form, relative to the code folder, so a person can also undo one with a
//! `!pattern` of their own (their patterns are read after the presets).
//!
//! Defaults follow what the Swift engine skips today (`Rules.skippedFolderNames`, `Rules.codeSkippedFolderNames`, hidden
//! folders). A preset that skips more than Swift does is off by default and listed under "Differences" in the crate
//! docs. `tests::defaults_on_are_what_swift_skips` pins this against the engine's tables.

use serde::{Deserialize, Serialize};

/// One preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    /// Other people's code a package manager or a repo keeps in a folder.
    Dependencies,
    /// What building and running leave behind.
    BuildOutput,
    /// Files a tool wrote from a description: designers, protocol buffers, migration snapshots.
    GeneratedCode,
    /// Web libraries copied into a project.
    BundledLibraries,
    /// Folders editors and version control keep beside the code.
    EditorFolders,
    /// Folders that are build output or dependencies in some repos and real source in others.
    MaybeSource,
}

/// Every preset, in the order the settings page lists them.
pub const ALL: [Preset; 6] = [
    Preset::Dependencies,
    Preset::BuildOutput,
    Preset::GeneratedCode,
    Preset::BundledLibraries,
    Preset::EditorFolders,
    Preset::MaybeSource,
];

/// What a preset covers.
#[derive(Clone, Copy, Debug)]
pub struct PresetInfo {
    /// Which one.
    pub preset: Preset,
    /// What a person sees when a file or folder is left out because of it.
    pub reason: &'static str,
    /// On for a new code folder.
    pub default_on: bool,
    /// Patterns in `.gitignore` form.
    pub patterns: &'static [&'static str],
    /// The patterns match in any letter case. The folder names Swift skips match in exactly the case written.
    pub any_case: bool,
}

/// Dependencies. On: Swift skips every name here except `jspm_packages` (a package manager's folder, same kind as
/// `node_modules`). `vendor` and its relatives are real source in a few repos; the person can switch the preset off.
const DEPENDENCIES: &[&str] = &[
    "node_modules/",
    "bower_components/",
    "jspm_packages/",
    "venv/",
    "site-packages/",
    "__pycache__/",
    "Pods/",
    "Carthage/",
    "vendor/",
    "Vendor/",
    "vendored/",
    "third_party/",
    "third-party/",
    "thirdparty/",
    "3rdparty/",
    "external/",
    "extern/",
    "deps/",
];

/// Build output. On: Swift skips every plain name here. The dot-folders at the end are skipped anyway as hidden
/// folders; they are listed so the preset says what it covers.
const BUILD_OUTPUT: &[&str] = &[
    "build/",
    "Build/",
    "dist/",
    "out/",
    "target/",
    "obj/",
    "coverage/",
    "htmlcov/",
    "generated/",
    "__generated__/",
    "wandb/",
    "mlruns/",
    "lightning_logs/",
    "DerivedData/",
    ".next/",
    ".nuxt/",
    ".svelte-kit/",
    ".turbo/",
    ".parcel-cache/",
];

/// Generated code. On, switchable, any letter case (`X.Generated.cs` is the usual .NET spelling). Files a designer, `protoc`, `grpc` or EF Core wrote: searching them finds the
/// tool's output, not what a person wrote. Hand-written code beside them stays: `Migrations/2024_AddOrders.cs` is
/// not matched (only its `.Designer.cs` and the `*ModelSnapshot.cs` are).
const GENERATED_CODE: &[&str] = &[
    "*.Designer.cs",
    "*.designer.cs",
    "*.g.cs",
    "*.g.i.cs",
    "*.generated.*",
    "*ModelSnapshot.cs",
    "*.pb.go",
    "*.pb.cc",
    "*.pb.h",
    "*_pb2.py",
    "*_pb2_grpc.py",
    "zz_generated.*",
];

/// Bundled web libraries. On, switchable, any letter case. Only known path shapes and versions in the name, never a bare name: a
/// person's own `bootstrap.ts` or `jquery-helpers.js` in a source folder stays. (`*.min.js`, `*.min.mjs` and
/// `*.min.css` are left out by the file rules whatever a preset says.)
const BUNDLED_LIBRARIES: &[&str] = &[
    // ASP.NET: libman and the classic Scripts folder.
    "**/wwwroot/lib/",
    "**/Scripts/jquery*.js",
    "**/Scripts/bootstrap*.js",
    "**/Scripts/modernizr*.js",
    "**/Scripts/popper*.js",
    "**/Scripts/moment*.js",
    // ASP.NET static files: `wwwroot/libs` and `wwwroot/plugins` hold copied libraries (AdminLTE and the like).
    "**/wwwroot/libs/",
    "**/wwwroot/plugins/",
    // `plugins/<well-known library>/`, called exactly that or that plus `-` or `.` and a version or suffix. A
    // person's own `plugins/billing/` is not on the list and stays.
    "**/plugins/bs-*/",
    "**/plugins/jquery/",
    "**/plugins/jquery[-.]*/",
    "**/plugins/bootstrap/",
    "**/plugins/bootstrap[-.]*/",
    "**/plugins/datatables/",
    "**/plugins/datatables[-.]*/",
    "**/plugins/select2/",
    "**/plugins/select2[-.]*/",
    "**/plugins/summernote/",
    "**/plugins/summernote[-.]*/",
    "**/plugins/chart.js/",
    "**/plugins/chart.js[-.]*/",
    "**/plugins/moment/",
    "**/plugins/moment[-.]*/",
    "**/plugins/codemirror/",
    "**/plugins/codemirror[-.]*/",
    "**/plugins/fullcalendar/",
    "**/plugins/fullcalendar[-.]*/",
    "**/plugins/flot/",
    "**/plugins/flot[-.]*/",
    "**/plugins/sweetalert2/",
    "**/plugins/sweetalert2[-.]*/",
    "**/plugins/toastr/",
    "**/plugins/toastr[-.]*/",
    "**/plugins/inputmask/",
    "**/plugins/inputmask[-.]*/",
    "**/plugins/fontawesome/",
    "**/plugins/fontawesome[-.]*/",
    "**/plugins/overlayscrollbars/",
    "**/plugins/overlayscrollbars[-.]*/",
    "**/plugins/popper/",
    "**/plugins/popper[-.]*/",
    "**/plugins/jszip/",
    "**/plugins/jszip[-.]*/",
    "**/plugins/pdfmake/",
    "**/plugins/pdfmake[-.]*/",
    "**/plugins/daterangepicker/",
    "**/plugins/daterangepicker[-.]*/",
    "**/plugins/icheck/",
    "**/plugins/icheck[-.]*/",
    "**/plugins/dropzone/",
    "**/plugins/dropzone[-.]*/",
    "**/plugins/tempusdominus/",
    "**/plugins/tempusdominus[-.]*/",
    "**/plugins/ion-rangeslider/",
    "**/plugins/ion-rangeslider[-.]*/",
    "**/plugins/jqvmap/",
    "**/plugins/jqvmap[-.]*/",
    "**/plugins/raphael/",
    "**/plugins/raphael[-.]*/",
    "**/plugins/sparklines/",
    "**/plugins/sparklines[-.]*/",
    "**/plugins/uplot/",
    "**/plugins/uplot[-.]*/",
    "**/plugins/pace-progress/",
    "**/plugins/pace-progress[-.]*/",
    "**/plugins/flag-icon-css/",
    "**/plugins/flag-icon-css[-.]*/",
    "**/plugins/ekko-lightbox/",
    "**/plugins/ekko-lightbox[-.]*/",
    "**/plugins/filterizr/",
    "**/plugins/filterizr[-.]*/",
    "**/plugins/ckeditor/",
    "**/plugins/ckeditor[-.]*/",
    "**/plugins/tinymce/",
    "**/plugins/tinymce[-.]*/",
    "**/plugins/kendo/",
    "**/plugins/kendo[-.]*/",
    // Vendored folders of web projects.
    "**/static/vendor/",
    "**/assets/vendor/",
    "**/public/vendor/",
    "**/static/lib/",
    "**/public/lib/",
    // A version in the name (`jquery-3.6.0.js`, `chart-2.9.css`) is not a glob: see `is_versioned_library_name`.
];

/// Libraries whose files carry a version in the name (`jquery-ui-1.12.1.custom.js`).
const KNOWN_LIBRARIES: &[&str] = &[
    "jquery",
    "bootstrap",
    "modernizr",
    "popper",
    "moment",
    "lodash",
    "underscore",
    "backbone",
    "angular",
    "react",
    "vue",
    "d3",
    "three",
    "chart",
    "highcharts",
    "leaflet",
    "select2",
    "datatables",
    "fullcalendar",
    "codemirror",
    "tinymce",
    "ckeditor",
    "kendo",
    "sweetalert",
    "sweetalert2",
    "toastr",
    "dropzone",
    "flot",
    "raphael",
    "handlebars",
    "knockout",
    "require",
    "axios",
    "ember",
    "mootools",
    "summernote",
    "inputmask",
    "fontawesome",
    "font-awesome",
    "daterangepicker",
    "icheck",
    "jszip",
    "pdfmake",
    "sparklines",
    "uplot",
    "ekko-lightbox",
    "filterizr",
];

/// A `.js` or `.css` file whose name says it is a copy of a library: the version ends the name (`name-1.2.3.js`,
/// `name-1.2.3.min.js`), or it starts with a well-known library and has a version in it (`jquery-ui-1.12.1.custom.js`).
/// `lesson-1.2-intro.js` is neither. This is part of the bundled libraries preset, any case.
pub fn is_versioned_library_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    let Some(stem) = lower
        .strip_suffix(".js")
        .or_else(|| lower.strip_suffix(".css"))
    else {
        return false;
    };
    let stem = stem.strip_suffix(".min").unwrap_or(stem);
    // `-1.2.3` at the end: digits, at least one dot, nothing else.
    if let Some((before, version)) = stem.rsplit_once('-')
        && !before.is_empty()
        && version.contains('.')
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return true;
    }
    // A known library, then a `-` and a digit somewhere, and later a `.` and a digit.
    KNOWN_LIBRARIES.iter().any(|library| {
        stem.strip_prefix(library)
            .is_some_and(|rest| rest.starts_with(['-', '.', '_']))
    }) && has_version_shape(stem)
}

/// A `-` and a digit, and later a `.` and a digit: what the first, looser rule (`*-[0-9]*.[0-9]*.js`) went by alone.
fn has_version_shape(stem: &str) -> bool {
    stem.match_indices('-').any(|(at, _)| {
        let rest = &stem[at + 1..];
        rest.starts_with(|c: char| c.is_ascii_digit())
            && rest
                .match_indices('.')
                .any(|(dot, _)| rest[dot + 1..].starts_with(|c: char| c.is_ascii_digit()))
    })
}

/// Whether the first, looser rule would have hidden `name` (`*-[0-9]*.[0-9]*.js` and `.css`), used to count what the
/// stricter one brings back.
pub(crate) fn matches_the_looser_version_rule(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower
        .strip_suffix(".js")
        .or_else(|| lower.strip_suffix(".css"))
        .is_some_and(has_version_shape)
}

/// Editor and tool folders. On: all of these start with a dot except `xcuserdata`, and Swift never walks into a
/// folder whose name starts with a dot, so on its own this changes nothing there.
const EDITOR_FOLDERS: &[&str] = &[
    ".vs/",
    ".idea/",
    ".vscode/",
    ".git/",
    ".svn/",
    ".hg/",
    ".fleet/",
    ".history/",
    "xcuserdata/",
];

/// A .NET project's own folders: left out (as build output) when the folder that holds them also holds a project or
/// solution file. For repos without a `.gitignore`; `bin`, `obj` and `packages` elsewhere are not touched.
pub const DOTNET_FOLDERS: &[&str] = &["bin", "obj", "packages"];

/// Extensions of folders macOS shows as one thing that no .NET project folder is called (`Acme.App` is a project,
/// `Foo.xcodeproj` is not). Left out by their name alone.
pub const PACKAGE_EXTENSIONS_BY_NAME: &[&str] = &[
    "xcodeproj",
    "xcworkspace",
    "photoslibrary",
    "photolibrary",
    "musiclibrary",
    "tvlibrary",
    "imovielibrary",
    "fcpbundle",
    "logicx",
    "band",
    "dmg",
    "dsym",
    "xcarchive",
    "rtfd",
];

/// Extensions that are also the names of .NET projects (`Acme.App`, `Acme.Plugin`, `Acme.Framework`, `X.Bundle`): in a
/// code folder such a folder is a bundle only if it looks like one inside (`Contents/Info.plist`, or `Info.plist` or
/// `Versions` at its top).
pub const PACKAGE_EXTENSIONS_BY_LOOK: &[&str] = &[
    "app",
    "framework",
    "bundle",
    "plugin",
    "appex",
    "xpc",
    "kext",
    "playground",
    "pkg",
];

/// Names of what a .NET build leaves in `bin` (folders: configurations and platforms).
pub fn is_build_output_folder(name: &str) -> bool {
    let lower = name.to_lowercase();
    ["debug", "release", "x86", "x64", "arm", "arm64", "anycpu"].contains(&lower.as_str())
        || lower.starts_with("netcoreapp")
        || lower.starts_with("netstandard")
        || (lower.starts_with("net") && lower[3..].starts_with(|c: char| c.is_ascii_digit()))
}

/// Whether `name` is a build's file (`*.dll`, `*.exe`, `*.pdb`).
pub fn is_build_output_file(name: &str) -> bool {
    let lower = name.to_lowercase();
    [".dll", ".exe", ".pdb"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// `Newtonsoft.Json.13.0.1`: a name, then a version of numbers (the last may carry a `-beta` or the like).
pub fn is_nuget_folder_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    let numbers = parts
        .iter()
        .rev()
        .take_while(|part| part.starts_with(|c: char| c.is_ascii_digit()))
        .count();
    let all_digits_but_last = parts[parts.len() - numbers..]
        .iter()
        .rev()
        .skip(1)
        .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()));
    numbers >= 2
        && all_digits_but_last
        && parts[..parts.len() - numbers]
            .iter()
            .any(|part| part.contains(|c: char| c.is_ascii_alphabetic()))
}

/// Whether `name` is a .NET project, solution or `packages.config` file.
pub fn is_dotnet_project_file(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower == "packages.config"
        || [".sln", ".slnx", ".csproj", ".vbproj", ".fsproj", ".sqlproj"]
            .iter()
            .any(|ext| lower.ends_with(ext))
}

/// Names that hold source in some repos: `bin` of scripts, `packages` of a monorepo, `lib` of a library. Off: Swift
/// reads them (and git leaves `bin` and `obj` out in most .NET repos anyway).
const MAYBE_SOURCE: &[&str] = &["bin/", "packages/", "lib/"];

/// The facts about one preset.
pub fn info(preset: Preset) -> PresetInfo {
    match preset {
        Preset::Dependencies => PresetInfo {
            preset,
            reason: "dependencies",
            default_on: true,
            patterns: DEPENDENCIES,
            any_case: false,
        },
        Preset::BuildOutput => PresetInfo {
            preset,
            reason: "build output",
            default_on: true,
            patterns: BUILD_OUTPUT,
            any_case: false,
        },
        Preset::GeneratedCode => PresetInfo {
            preset,
            reason: "generated code",
            default_on: true,
            patterns: GENERATED_CODE,
            any_case: true,
        },
        Preset::BundledLibraries => PresetInfo {
            preset,
            reason: "bundled web library",
            default_on: true,
            patterns: BUNDLED_LIBRARIES,
            any_case: true,
        },
        Preset::EditorFolders => PresetInfo {
            preset,
            reason: "editor or tool folder",
            default_on: true,
            patterns: EDITOR_FOLDERS,
            any_case: false,
        },
        Preset::MaybeSource => PresetInfo {
            preset,
            reason: "bin, packages or lib folder",
            default_on: false,
            patterns: MAYBE_SOURCE,
            any_case: false,
        },
    }
}

/// Which presets are on for one code folder. A missing field takes the preset's default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Presets {
    /// [`Preset::Dependencies`].
    pub dependencies: bool,
    /// [`Preset::BuildOutput`].
    pub build_output: bool,
    /// [`Preset::GeneratedCode`].
    pub generated_code: bool,
    /// [`Preset::BundledLibraries`].
    pub bundled_libraries: bool,
    /// [`Preset::EditorFolders`].
    pub editor_folders: bool,
    /// [`Preset::MaybeSource`].
    pub maybe_source: bool,
}

impl Default for Presets {
    fn default() -> Self {
        Presets {
            dependencies: info(Preset::Dependencies).default_on,
            build_output: info(Preset::BuildOutput).default_on,
            generated_code: info(Preset::GeneratedCode).default_on,
            bundled_libraries: info(Preset::BundledLibraries).default_on,
            editor_folders: info(Preset::EditorFolders).default_on,
            maybe_source: info(Preset::MaybeSource).default_on,
        }
    }
}

impl Presets {
    /// Whether `preset` is on.
    pub fn is_on(&self, preset: Preset) -> bool {
        match preset {
            Preset::Dependencies => self.dependencies,
            Preset::BuildOutput => self.build_output,
            Preset::GeneratedCode => self.generated_code,
            Preset::BundledLibraries => self.bundled_libraries,
            Preset::EditorFolders => self.editor_folders,
            Preset::MaybeSource => self.maybe_source,
        }
    }

    /// Switches `preset` on or off.
    pub fn set(&mut self, preset: Preset, on: bool) {
        match preset {
            Preset::Dependencies => self.dependencies = on,
            Preset::BuildOutput => self.build_output = on,
            Preset::GeneratedCode => self.generated_code = on,
            Preset::BundledLibraries => self.bundled_libraries = on,
            Preset::EditorFolders => self.editor_folders = on,
            Preset::MaybeSource => self.maybe_source = on,
        }
    }

    /// Every preset off.
    pub fn none() -> Self {
        let mut presets = Presets::default();
        for preset in ALL {
            presets.set(preset, false);
        }
        presets
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn folder_names(preset: Preset) -> BTreeSet<String> {
        info(preset)
            .patterns
            .iter()
            .filter_map(|pattern| pattern.strip_suffix('/'))
            .filter(|name| !name.contains('/') && !name.contains('*'))
            .map(str::to_owned)
            .collect()
    }

    /// Every difference from what Swift skips, on by default, is listed here on purpose.
    #[test]
    fn defaults_on_differ_from_swift_only_where_listed() {
        let mut on = BTreeSet::new();
        for preset in ALL {
            if info(preset).default_on {
                on.extend(folder_names(preset));
            }
        }
        let swift: BTreeSet<String> = engine::kinds::SKIPPED_FOLDER_NAMES
            .iter()
            .chain(engine::kinds::CODE_SKIPPED_FOLDER_NAMES)
            .map(|name| (*name).to_owned())
            .collect();
        let missing: Vec<_> = swift.difference(&on).collect();
        assert!(
            missing.is_empty(),
            "Swift skips these, no preset on by default does: {missing:?}"
        );
        // Folder names skipped beyond Swift: dot-folders (Swift never walks into them), and these two.
        let extras: BTreeSet<_> = on
            .difference(&swift)
            .filter(|name| !name.starts_with('.'))
            .cloned()
            .collect();
        let allowed: BTreeSet<String> = ["xcuserdata", "jspm_packages"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(extras, allowed);
        // File patterns on by default: Swift reads all of these files (the only ones it skips by name are the
        // `*.min.*` the file rules handle). The .NET folders rule (bin, obj, packages beside a project file) is
        // `DOTNET_FOLDERS`, in the build output preset.
        let patterns: BTreeSet<&str> = ALL
            .into_iter()
            .filter(|preset| info(*preset).default_on)
            .flat_map(|preset| info(preset).patterns.iter().copied())
            .filter(|pattern| {
                !pattern.ends_with('/')
                    || pattern.contains('/') && pattern.trim_end_matches('/').contains('/')
            })
            .collect();
        let expected: BTreeSet<&str> = GENERATED_CODE
            .iter()
            .chain(BUNDLED_LIBRARIES)
            .copied()
            .collect();
        assert_eq!(patterns, expected);
        assert_eq!(DOTNET_FOLDERS, ["bin", "obj", "packages"]);
    }

    #[test]
    fn nuget_folder_names_and_build_output_names() {
        for name in [
            "Newtonsoft.Json.13.0.1",
            "Foo.1.0",
            "Foo.Bar.2.0.0-beta1",
            "log4net.2.0.8",
        ] {
            assert!(is_nuget_folder_name(name), "{name}");
        }
        for name in ["ui", "core", "v1.2", "1.2.3", "my.lib", "Foo.Bar"] {
            assert!(!is_nuget_folder_name(name), "{name}");
        }
        assert!(is_build_output_folder("Debug") && is_build_output_folder("net8.0"));
        assert!(!is_build_output_folder("scripts") && !is_build_output_folder("network"));
    }

    #[test]
    fn only_the_ambiguous_folders_preset_is_off() {
        assert!(!info(Preset::MaybeSource).default_on);
        for preset in [Preset::GeneratedCode, Preset::BundledLibraries] {
            assert!(
                info(preset).default_on,
                "{preset:?}: the owner can switch it off"
            );
        }
    }

    #[test]
    fn every_preset_has_patterns_and_a_reason() {
        for preset in ALL {
            assert!(!info(preset).patterns.is_empty());
            assert!(!info(preset).reason.is_empty());
        }
    }

    #[test]
    fn missing_fields_take_the_default() {
        let presets: Presets = serde_json::from_str(r#"{"build_output": false}"#).unwrap();
        assert!(!presets.build_output);
        assert!(presets.dependencies);
        assert!(presets.generated_code);
    }
}
