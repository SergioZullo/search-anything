//! One answer from two searchers. A document question goes to both engines and what comes back is made one list; a
//! code question goes to the Rust engine alone and is not merged.
//!
//! The rules (the brief's): sort by score, best first; a tie goes to the Rust engine's hit, then to the path; cut to the
//! limit that was asked; `strong` is worked out again over the merged list by the rule the engines use
//! (`engine::query::strong_count`); `meaning` is true when either said so. An engine that failed or was too slow leaves
//! its kinds out and the reply says so in `partial`, never an empty list that looks like "nothing found". An engine that
//! was not asked (it has no index yet) is not missing.
//!
//! `segment_id`s are the engines' own and mean nothing across them, so each hit says which engine it came from
//! (`engine`: "rust" or "swift") and `text` asks that one.

use crate::engines::Engine;
use serde_json::{json, Value};

/// What one engine gave back.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Not asked: nothing there to ask (no index yet).
    NotAsked,
    /// Its reply (`hits`, `strong`, `meaning`, `ms`).
    Answered(Value),
    /// It failed, with its words.
    Failed(String),
    /// The other had answered and this one took more than the grace time.
    TooSlow,
}

/// The kinds of result each engine gives, for the note that says which are missing.
pub fn kinds_of(engine: Engine) -> &'static [&'static str] {
    match engine {
        Engine::Rust => &["doc"],
        Engine::Swift => &["pdf", "doc", "image", "screenshot", "audio", "video"],
    }
}

/// A segment id that says whose it is: the Rust engine's are even, the Swift engine's odd. The pages hand it back as it
/// is (`text`), and only this module reads it, so the two engines' numbers can't be mixed up.
pub fn tag_segment(engine: Engine, id: i64) -> i64 {
    id * 2 + i64::from(engine == Engine::Swift)
}

/// Whose a tagged segment id is, and the engine's own number.
pub fn untag_segment(tagged: i64) -> (Engine, i64) {
    (if tagged.rem_euclid(2) == 1 { Engine::Swift } else { Engine::Rust }, tagged.div_euclid(2))
}

/// A reply of one engine, its hits marked as that engine's (a question about code is not merged with anything).
pub fn tagged(engine: Engine, mut reply: Value) -> Value {
    for hit in reply["hits"].as_array_mut().into_iter().flatten() {
        hit["engine"] = json!(engine.name());
        if let Some(id) = hit["segment_id"].as_i64() {
            hit["segment_id"] = json!(tag_segment(engine, id));
        }
    }
    reply
}

/// The two engines' `status` replies as one: counts added, the encoder ready when either is.
pub fn merge_status(rust: Option<Value>, swift: Option<Value>) -> Value {
    let mut out = swift.clone().unwrap_or_else(|| json!({}));
    for key in ["files", "searchable", "pending", "unfinished", "vectors"] {
        let total: u64 = [&rust, &swift].iter().filter_map(|reply| reply.as_ref()).map(|reply| reply[key].as_u64().unwrap_or(0)).sum();
        out[key] = json!(total);
    }
    if let Some(rust) = &rust {
        out["code_vectors"] = rust["code_vectors"].clone();
        if out["encoder"] != "ready" {
            out["encoder"] = rust["encoder"].clone();
        }
        if out["index"].is_null() {
            out["index"] = rust["index"].clone();
        }
        // The Rust engine's states by side; the Swift engine sends none (ready).
        if !rust["index_state"].is_null() {
            out["index_state"] = rust["index_state"].clone();
        }
    }
    out
}

/// `summaries` of the two engines: a folder in both is added up field by field (counts, kinds, reasons).
pub fn merge_summaries(rust: Option<Value>, swift: Option<Value>) -> Value {
    let mut roots: Vec<Value> = Vec::new();
    for reply in [swift, rust].into_iter().flatten() {
        for root in reply["roots"].as_array().into_iter().flatten() {
            let Some(position) = roots.iter().position(|known| known["path"] == root["path"]) else {
                roots.push(root.clone());
                continue;
            };
            let known = &mut roots[position];
            for key in ["indexed", "pending", "failed", "skipped", "unfinished", "files"] {
                known[key] = json!(known[key].as_u64().unwrap_or(0) + root[key].as_u64().unwrap_or(0));
            }
            for key in ["missing", "unreadable"] {
                known[key] = json!(known[key] == true || root[key] == true);
            }
            for key in ["kinds", "skipped_reasons"] {
                let mut counted: serde_json::Map<String, Value> = known[key].as_object().cloned().unwrap_or_default();
                for (name, count) in root[key].as_object().into_iter().flatten() {
                    let total = counted.get(name).and_then(Value::as_u64).unwrap_or(0) + count.as_u64().unwrap_or(0);
                    counted.insert(name.clone(), json!(total));
                }
                known[key] = Value::Object(counted);
            }
        }
    }
    json!({"roots": roots})
}

/// The two outcomes of one document question as one reply.
pub fn merge(rust: Outcome, swift: Outcome, limit: usize) -> Value {
    let mut hits: Vec<(Engine, Value)> = Vec::new();
    let mut meaning = false;
    let mut warnings: Vec<Value> = Vec::new();
    let mut missing: Vec<(Engine, String)> = Vec::new();
    let mut answered = 0;
    let mut not_indexed: Vec<Engine> = Vec::new();
    let mut unreadable: Vec<Engine> = Vec::new();
    for (engine, outcome) in [(Engine::Rust, rust), (Engine::Swift, swift)] {
        match outcome {
            Outcome::NotAsked => {}
            Outcome::Answered(reply) => {
                answered += 1;
                // `index_state` (absent: ready): "none" is not indexed yet, "unreadable" is a problem; neither is "nothing found".
                match reply["index_state"].as_str() {
                    Some("none") => not_indexed.push(engine),
                    Some("unreadable") => unreadable.push(engine),
                    _ => {}
                }
                meaning |= reply["meaning"].as_bool().unwrap_or(false);
                if let Some(warning) = reply.get("warning") {
                    warnings.push(warning.clone());
                }
                for hit in reply["hits"].as_array().into_iter().flatten() {
                    hits.push((engine, tagged(engine, json!({"hits": [hit]}))["hits"][0].clone()));
                }
            }
            Outcome::Failed(why) => missing.push((engine, why)),
            Outcome::TooSlow => missing.push((engine, "it took too long".to_string())),
        }
    }
    if answered == 0 && !missing.is_empty() {
        // Nothing to show is not "nothing found".
        let why: Vec<String> = missing.iter().map(|(engine, why)| format!("{}: {why}", engine.name())).collect();
        return json!({"ok": false, "error": format!("search failed ({})", why.join("; "))});
    }
    let score = |hit: &Value| hit["score"].as_f64().unwrap_or(0.0);
    hits.sort_by(|(a_engine, a), (b_engine, b)| {
        score(b).total_cmp(&score(a)).then(a_engine.cmp(b_engine)).then_with(|| a["path"].as_str().cmp(&b["path"].as_str()))
    });
    hits.truncate(limit);
    let scores: Vec<f64> = hits.iter().map(|(_, hit)| score(hit)).collect();
    let mut reply = json!({
        "hits": hits.into_iter().map(|(_, hit)| hit).collect::<Vec<_>>(),
        "strong": engine::query::strong_count(&scores, engine::query::STRONG_RATIO),
        "meaning": meaning,
    });
    if let Some(warning) = warnings.into_iter().next() {
        reply["warning"] = warning;
    }
    if !not_indexed.is_empty() {
        let kinds: Vec<&str> = not_indexed.iter().flat_map(|engine| kinds_of(*engine).iter().copied()).collect();
        reply["not_indexed"] = json!({"engines": not_indexed.iter().map(|engine| engine.name()).collect::<Vec<_>>(), "kinds": kinds});
    }
    for engine in unreadable {
        missing.push((engine, "its index can't be read".to_string()));
    }
    if !missing.is_empty() {
        let mut kinds: Vec<&str> = Vec::new();
        for (engine, _) in &missing {
            for kind in kinds_of(*engine) {
                if !kinds.contains(kind) {
                    kinds.push(kind);
                }
            }
        }
        let why: serde_json::Map<String, Value> = missing.iter().map(|(engine, why)| (engine.name().to_string(), json!(why))).collect();
        reply["partial"] = json!({"engines": missing.iter().map(|(engine, _)| engine.name()).collect::<Vec<_>>(), "kinds": kinds, "why": why});
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(path: &str, score: f64, kind: &str) -> Value {
        json!({"path": path, "paths": [path], "kind": kind, "score": score, "segment_id": 7})
    }

    fn reply(hits: &[Value], meaning: bool) -> Outcome {
        Outcome::Answered(json!({"hits": hits, "strong": hits.len(), "meaning": meaning, "ms": {"embed": 1, "search": 2}}))
    }

    fn paths(merged: &Value) -> Vec<&str> {
        merged["hits"].as_array().unwrap().iter().filter_map(|hit| hit["path"].as_str()).collect()
    }

    #[test]
    fn hits_of_both_engines_are_one_list_by_score() {
        let merged = merge(reply(&[hit("/a.md", 0.9, "doc"), hit("/c.md", 0.5, "doc")], false),
                           reply(&[hit("/b.pdf", 0.7, "pdf")], true), 10);
        assert_eq!(paths(&merged), ["/a.md", "/b.pdf", "/c.md"]);
    }

    #[test]
    fn a_tie_goes_to_the_rust_hit_then_to_the_path() {
        let merged = merge(reply(&[hit("/z.md", 0.8, "doc"), hit("/y.md", 0.8, "doc")], false),
                           reply(&[hit("/a.pdf", 0.8, "pdf"), hit("/b.pdf", 0.8, "pdf")], false), 10);
        assert_eq!(paths(&merged), ["/y.md", "/z.md", "/a.pdf", "/b.pdf"]);
    }

    #[test]
    fn the_list_is_cut_to_the_limit_asked_and_strong_is_worked_out_again_over_it() {
        let merged = merge(reply(&[hit("/a.md", 1.0, "doc"), hit("/b.md", 0.9, "doc")], false),
                           reply(&[hit("/c.pdf", 0.4, "pdf"), hit("/d.pdf", 0.3, "pdf")], false), 3);
        assert_eq!(paths(&merged), ["/a.md", "/b.md", "/c.pdf"]);
        // 0.4 is under half of the top score, 1.0: the merged list has two strong hits, whatever each engine said.
        assert_eq!(merged["strong"], 2);
    }

    #[test]
    fn meaning_is_true_when_either_engine_used_it() {
        assert_eq!(merge(reply(&[], false), reply(&[], true), 5)["meaning"], true);
        assert_eq!(merge(reply(&[], false), reply(&[], false), 5)["meaning"], false);
    }

    #[test]
    fn segment_ids_of_the_two_engines_are_never_the_same_number_and_come_back_apart() {
        let merged = merge(reply(&[hit("/a.md", 0.9, "doc")], false), reply(&[hit("/b.pdf", 0.7, "pdf")], false), 10);
        let ids: Vec<i64> = merged["hits"].as_array().unwrap().iter().filter_map(|hit| hit["segment_id"].as_i64()).collect();
        assert_eq!(ids, [14, 15], "both engines said 7");
        assert_eq!(untag_segment(14), (Engine::Rust, 7));
        assert_eq!(untag_segment(15), (Engine::Swift, 7));
        assert_eq!(untag_segment(tag_segment(Engine::Swift, 0)), (Engine::Swift, 0));
    }

    #[test]
    fn status_and_summaries_of_both_are_added_field_by_field() {
        let status = merge_status(Some(json!({"files": 3, "searchable": 2, "pending": 1, "unfinished": 0, "vectors": 5, "code_vectors": 9, "encoder": "stopped"})),
                                  Some(json!({"files": 10, "searchable": 10, "pending": 0, "unfinished": 2, "vectors": 50, "encoder": "ready", "index": "/i"})));
        assert_eq!((status["files"].as_u64(), status["pending"].as_u64(), status["unfinished"].as_u64(), status["vectors"].as_u64()),
                   (Some(13), Some(1), Some(2), Some(55)));
        assert_eq!((status["encoder"].as_str(), status["code_vectors"].as_u64()), (Some("ready"), Some(9)));
        let one = |kinds: Value, indexed: u64| json!({"roots": [{"path": "/d", "missing": false, "unreadable": false, "indexed": indexed, "pending": 0,
            "failed": 0, "skipped": 0, "unfinished": 0, "files": indexed, "kinds": kinds, "skipped_reasons": {}}]});
        let summaries = merge_summaries(Some(one(json!({"doc": 2}), 2)), Some(one(json!({"pdf": 3, "doc": 1}), 4)));
        assert_eq!(summaries["roots"].as_array().map(Vec::len), Some(1));
        assert_eq!(summaries["roots"][0]["files"], 6);
        assert_eq!(summaries["roots"][0]["kinds"], json!({"doc": 3, "pdf": 3}));
    }

    #[test]
    fn an_index_not_made_yet_is_said_and_an_unreadable_one_is_a_problem_never_nothing_found() {
        let none = Outcome::Answered(json!({"hits": [], "strong": 0, "meaning": false, "index_state": "none"}));
        let merged = merge(none.clone(), reply(&[hit("/b.pdf", 0.7, "pdf")], false), 10);
        assert_eq!(merged["not_indexed"]["engines"], json!(["rust"]));
        assert_eq!(paths(&merged), ["/b.pdf"]);
        let bad = Outcome::Answered(json!({"hits": [], "strong": 0, "meaning": false, "index_state": "unreadable"}));
        assert_eq!(merge(bad, reply(&[], false), 10)["partial"]["engines"], json!(["rust"]));
        assert!(merge(reply(&[], false), reply(&[], false), 10).get("not_indexed").is_none());
    }

    #[test]
    fn each_hit_says_which_engine_it_came_from() {
        let merged = merge(reply(&[hit("/a.md", 0.9, "doc")], false), reply(&[hit("/b.pdf", 0.7, "pdf")], false), 10);
        let engines: Vec<&str> = merged["hits"].as_array().unwrap().iter().filter_map(|hit| hit["engine"].as_str()).collect();
        assert_eq!(engines, ["rust", "swift"]);
    }

    #[test]
    fn an_engine_that_failed_leaves_the_others_answer_and_a_note_of_what_is_missing() {
        let merged = merge(Outcome::Failed("the engine stopped".into()), reply(&[hit("/b.pdf", 0.7, "pdf")], true), 10);
        assert_eq!(paths(&merged), ["/b.pdf"]);
        assert_eq!(merged["partial"]["engines"], json!(["rust"]));
        assert_eq!(merged["partial"]["kinds"], json!(["doc"]));
        assert_eq!(merged["partial"]["why"]["rust"], "the engine stopped");
    }

    #[test]
    fn an_engine_that_was_too_slow_is_missing_too_and_says_so() {
        let merged = merge(reply(&[hit("/a.md", 0.9, "doc")], false), Outcome::TooSlow, 10);
        assert_eq!(paths(&merged), ["/a.md"]);
        assert_eq!(merged["partial"]["engines"], json!(["swift"]));
        assert_eq!(merged["partial"]["kinds"], json!(["pdf", "doc", "image", "screenshot", "audio", "video"]));
    }

    #[test]
    fn an_engine_not_asked_is_not_missing() {
        let merged = merge(reply(&[hit("/a.md", 0.9, "doc")], false), Outcome::NotAsked, 10);
        assert_eq!(paths(&merged), ["/a.md"]);
        assert!(merged.get("partial").is_none());
    }

    #[test]
    fn both_failing_is_an_error_and_not_an_empty_list() {
        let merged = merge(Outcome::Failed("a".into()), Outcome::TooSlow, 10);
        assert_eq!(merged["ok"], false);
        assert!(merged.get("hits").is_none());
    }

    #[test]
    fn both_answering_nothing_is_an_empty_list_without_a_note() {
        let merged = merge(reply(&[], false), reply(&[], false), 10);
        assert_eq!(merged["hits"], json!([]));
        assert!(merged.get("partial").is_none());
    }
}
