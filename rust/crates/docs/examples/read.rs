//! Reads one file with this crate and says what came out: `cargo run -p docs --example read -- <file>`. Prints the type's
//! answer in a line (the length in bytes and the first 80 characters, or the error), for measuring a file alone with
//! `/usr/bin/time -l`.

fn main() -> std::process::ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: read <file>");
        return std::process::ExitCode::from(2);
    };
    let extension = std::path::Path::new(&path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_owned();
    let Ok(file) = std::fs::File::open(&path) else {
        eprintln!("can't open {path}");
        return std::process::ExitCode::from(2);
    };
    let Ok(size) = file.metadata().map(|m| m.len()) else {
        return std::process::ExitCode::from(2);
    };
    // The way the document worker reads: through a 64 KiB buffer, seeking.
    let started = std::time::Instant::now();
    let answer = docs::text_from_reader(
        &extension,
        std::io::BufReader::with_capacity(64 << 10, file),
        size,
    );
    match answer {
        Ok(text) => println!(
            "{} bytes of text in {:.2?}: {:?}",
            text.len(),
            started.elapsed(),
            text.chars().take(80).collect::<String>()
        ),
        Err(why) => println!("{why} in {:.2?}", started.elapsed()),
    }
    std::process::ExitCode::SUCCESS
}
