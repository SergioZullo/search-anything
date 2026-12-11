//! Finds `Vendor/llama`, links it and generates the bindings.
//!
//! The directory is `<repo>/Vendor/llama` unless `LLAMA_DIR` names another. It must hold `include/` and `lib/`, which
//! `scripts/build-llama.sh` makes.
use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, exit};

/// What the `llama` crate calls, and nothing more. Types the functions mention come along by themselves.
const FUNCTIONS: &[&str] = &[
    "llama_log_set",
    "llama_backend_init",
    "llama_model_default_params",
    "llama_model_load_from_file",
    "llama_model_free",
    "llama_model_n_embd_out",
    "llama_model_n_ctx_train",
    "llama_vocab_n_tokens",
    "llama_vocab_get_text",
    "llama_model_get_vocab",
    "llama_vocab_eos",
    "llama_tokenize",
    "llama_context_default_params",
    "llama_init_from_model",
    "llama_free",
    "llama_set_n_threads",
    "llama_batch_ext_init",
    "llama_batch_ext_free",
    "llama_batch_ext_clear",
    "llama_batch_ext_add_token",
    "llama_batch_ext_set_pos",
    "llama_batch_ext_set_output_embd",
    "llama_process",
    "llama_get_embeddings_seq",
    "ggml_backend_dev_by_type",
    // The generator (`llama::Generator`): chat text in, text out. No llama.cpp sampler is used: the token is chosen in Rust.
    "llama_model_has_encoder",
    "llama_model_has_decoder",
    "llama_model_chat_template",
    "llama_model_n_params",
    "llama_model_size",
    "llama_chat_apply_template",
    "llama_vocab_get_attr",
    "llama_vocab_type",
    "llama_vocab_is_eog",
    "llama_token_to_piece",
    "llama_batch_get_one",
    "llama_decode",
    "llama_get_logits_ith",
    "llama_get_memory",
    "llama_memory_clear",
    "llama_memory_seq_pos_max",
    "llama_n_ctx",
    "llama_n_batch",
    "llama_synchronize",
];

fn main() {
    println!("cargo:rerun-if-env-changed=LLAMA_DIR");
    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-changed=build.rs");

    let llama = locate();
    link(&llama);
    generate(&llama);
}

fn fail(message: &str) -> ! {
    eprintln!("error: llama-sys: {message}");
    exit(1);
}

fn locate() -> PathBuf {
    let dir = match env::var_os("LLAMA_DIR") {
        Some(dir) => PathBuf::from(dir),
        // rust/crates/llama-sys -> the repository root is three levels up.
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Vendor/llama"),
    };
    let header = dir.join("include/llama.h");
    let lib = dir.join("lib");
    if !header.is_file() || !lib.is_dir() {
        fail(&format!(
            "llama.cpp was not found in {} (looked for include/llama.h and lib/). Build it once with \
             scripts/build-llama.sh, or point LLAMA_DIR at a build.",
            dir.display()
        ));
    }
    dir.canonicalize().unwrap_or(dir)
}

fn link(llama: &Path) {
    let lib = llama.join("lib");
    println!("cargo:rerun-if-changed={}", lib.display());
    println!("cargo:rerun-if-changed={}", llama.join("include").display());
    println!("cargo:rustc-link-search=native={}", lib.display());
    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => {
            if !lib.join("libllamacpp.a").is_file() {
                fail(&format!(
                    "{} is missing: run scripts/build-llama.sh",
                    lib.join("libllamacpp.a").display()
                ));
            }
            println!("cargo:rustc-link-lib=static=llamacpp");
            println!("cargo:rustc-link-lib=c++");
            for framework in ["Accelerate", "Foundation", "Metal", "MetalKit"] {
                println!("cargo:rustc-link-lib=framework={framework}");
            }
            link_clang_runtime();
        }
        // UNTESTED: scripts/build-llama.sh builds shared libraries on Linux and Windows (ggml's backends are modules
        // loaded at run time). Nothing here has been built or run on those systems; the names follow the script.
        Ok("linux") => {
            for name in ["llama", "mtmd", "ggml", "ggml-base"] {
                println!("cargo:rustc-link-lib=dylib={name}");
            }
            println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib.display());
        }
        Ok("windows") => {
            for name in ["llama", "mtmd", "ggml", "ggml-base"] {
                println!("cargo:rustc-link-lib=dylib={name}");
            }
        }
        other => fail(&format!(
            "unsupported target system {other:?}: only macOS has been set up"
        )),
    }
}

/// ggml's Metal code uses `@available`, which calls `___isPlatformVersionAtLeast` from clang's runtime library. rustc links
/// with `-nodefaultlibs` and its own builtins no longer define that symbol (rustc 1.99.1), so the library is named here.
fn link_clang_runtime() {
    let resource_dir = Command::new("clang").arg("--print-resource-dir").output();
    let dir = match resource_dir {
        Ok(out) if out.status.success() => {
            PathBuf::from(String::from_utf8_lossy(&out.stdout).trim())
        }
        _ => fail(
            "could not ask clang where its runtime is (`clang --print-resource-dir`); install the Xcode command line tools",
        ),
    };
    let runtime = dir.join("lib/darwin/libclang_rt.osx.a");
    if !runtime.is_file() {
        fail(&format!(
            "{} is missing; the Xcode command line tools are incomplete",
            runtime.display()
        ));
    }
    // `rustc-link-arg` would only reach this crate's own targets, not the crates that depend on it.
    println!(
        "cargo:rustc-link-search=native={}",
        dir.join("lib/darwin").display()
    );
    println!("cargo:rustc-link-lib=static=clang_rt.osx");
}

fn generate(llama: &Path) {
    let mut builder = bindgen::Builder::default()
        .header("wrapper.h")
        .clang_arg(format!("-I{}", llama.join("include").display()))
        .rust_edition(bindgen::RustEdition::Edition2024)
        .rustified_enum("llama_pooling_type")
        .rustified_enum("llama_process_type")
        .allowlist_type("ggml_backend_dev_type")
        .allowlist_type("ggml_log_level")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()));
    for function in FUNCTIONS {
        builder = builder.allowlist_function(function);
    }
    let bindings = match builder.generate() {
        Ok(bindings) => bindings,
        Err(error) => fail(&format!(
            "bindgen could not read {}: {error}",
            llama.join("include").display()
        )),
    };
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap_or_else(|| fail("OUT_DIR is not set")));
    if let Err(error) = bindings.write_to_file(out.join("bindings.rs")) {
        fail(&format!("could not write the bindings: {error}"));
    }
}
