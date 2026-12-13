//! Words that stand together: whether the query's words sit within a few words of each other in one stretch.
//!
//! FTS5's `NEAR` is only honest when every word is a different word to the index. Two patterns that share a stem
//! ("studio studios", the same word twice) or where one is a prefix of the other ("pottery pot*") match one single
//! occurrence, and the stretch would count as holding both. So the expression is built only when the stems are
//! distinct, found with the index's own tokenizer, and a word that tokenizes to nothing or to several tokens gives no
//! expression at all.

use crate::error::Result;
use crate::schema::TOKENIZER;
use rusqlite::Connection;

/// One of the query's FTS5 patterns, taken apart: `"word"` or `"word"*`.
struct Pattern<'a> {
    word: &'a str,
    prefix: bool,
}

fn parse(pattern: &str) -> Option<Pattern<'_>> {
    let (inner, prefix) = match pattern.strip_suffix('*') {
        Some(rest) => (rest, true),
        None => (pattern, false),
    };
    let word = inner.strip_prefix('"')?.strip_suffix('"')?;
    // A quote inside would end the phrase early; the callers never make one, so it is not a word to trust.
    (!word.is_empty() && !word.contains('"')).then_some(Pattern { word, prefix })
}

/// The one token the index's tokenizer makes of `word` (after the stemmer), or `None` if it makes none or several.
fn stem(conn: &Connection, word: &str) -> Result<Option<String>> {
    conn.execute("DELETE FROM t", [])?;
    conn.execute("INSERT INTO t(x) VALUES (?1)", [word])?;
    let mut stmt = conn.prepare("SELECT term FROM v LIMIT 2")?;
    let tokens: Vec<String> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(match tokens.as_slice() {
        [one] => Some(one.clone()),
        _ => None,
    })
}

/// The expression that finds stretches holding all of `patterns` within `window` words of each other, or `None` when
/// that would not mean what it says: fewer than two patterns, one that is not a plain quoted word, one that tokenizes to
/// nothing or to several tokens, two with the same stem, or one that is a prefix of another's stem.
pub fn near_expression(patterns: &[String], window: usize) -> Result<Option<String>> {
    if patterns.len() < 2 {
        return Ok(None);
    }
    let Some(parsed) = patterns
        .iter()
        .map(|p| parse(p))
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    // The tokenizer of the index, in a database of its own that lives for this call: a few microseconds of SQLite.
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(&format!(
        "CREATE VIRTUAL TABLE t USING fts5(x, tokenize = \"{TOKENIZER}\");
         CREATE VIRTUAL TABLE v USING fts5vocab(t, 'row');"
    ))?;
    let mut stems: Vec<(String, bool)> = Vec::with_capacity(parsed.len());
    for p in &parsed {
        let Some(s) = stem(&conn, p.word)? else {
            return Ok(None);
        };
        stems.push((s, p.prefix));
    }
    for (i, (a, a_prefix)) in stems.iter().enumerate() {
        for (b, b_prefix) in &stems[i + 1..] {
            let overlap =
                a == b || (*a_prefix && b.starts_with(a)) || (*b_prefix && a.starts_with(b));
            if overlap {
                return Ok(None);
            }
        }
    }
    Ok(Some(format!("NEAR({}, {window})", patterns.join(" "))))
}
