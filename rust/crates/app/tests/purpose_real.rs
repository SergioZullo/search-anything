//! The purpose level with the real language model, on a few methods. Needs the model file and a graphics chip, so it is
//! ignored unless asked for:
//! `PURPOSE_MODEL=<Qwen3.5-2B-Q4_K_M.gguf> cargo test -p search-anything-engine --test purpose_real -- --ignored`
//! The encoder is the fake one: the real one is the ranking test's business. Nothing is downloaded.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::emit::{Recorder, Sink};
use app::indexer::Shared;
use app::purpose::{self, LlamaSummarySource};
use app::service::{Options, Service};
use common::*;
use std::sync::Arc;
use std::time::Duration;

const CSHARP: &str = "namespace Shop;\n\n/// <summary>Takes orders.</summary>\npublic class OrderService\n{\n    public void Cancel(int id)\n    {\n        var order = Find(id);\n        order.State = OrderState.Cancelled;\n        Save(order);\n    }\n\n    public decimal Total(int id)\n    {\n        var order = Find(id);\n        decimal sum = 0;\n        foreach (var line in order.Lines) sum += line.Price * line.Count;\n        return sum;\n    }\n}\n";

#[test]
#[ignore = "needs the model file (PURPOSE_MODEL) and a graphics chip"]
fn the_real_model_describes_the_methods_of_a_small_file_and_they_are_stored_with_vectors() {
    let model = std::env::var("PURPOSE_MODEL").expect("PURPOSE_MODEL names the model file");
    let bench = Bench::new();
    bench.write("Orders.cs", CSHARP);
    let mut config = bench.config();
    config.code[0].enhance.structure = true;
    config.code[0].enhance.purpose = true;
    let options = Options {
        index: bench.index.clone(),
        config,
        limits: governor::Limits {
            memory_mb: 2000,
            share: governor::GraphicsShare::Full,
            ..governor::Limits::default()
        },
        backfill: true,
        prune: false,
        restarted: false,
        linger: Duration::ZERO,
        new_limit: 50,
        wait_with_model: Duration::from_secs(30),
        home: String::new(),
    };
    let sink: Arc<dyn Sink> = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut service = Service::open(
        options,
        FakeSource::new(),
        FakeHost::new(),
        sink,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    service.set_purpose_source(Box::new(LlamaSummarySource::new(Some(model.into()), false)));
    service.serve().unwrap();
    let reader = summaries::Reader::open(&bench.code_index(), purpose::summaries_config()).unwrap();
    let stats = reader.stats().unwrap();
    assert_eq!(stats.summaries, 2, "{stats:?}");
    assert_eq!(stats.embedded, 2, "{stats:?}");
}
