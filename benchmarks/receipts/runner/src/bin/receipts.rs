use std::path::PathBuf;

use parsanol_bench_receipts as harness;
use serde_json::{json, Value};

fn parse_outcome_json(outcome: &harness::ParseOutcome) -> Value {
    json!({
        "engine": outcome.engine,
        "total_bytes": outcome.total_bytes,
        "total_cpu_ns": outcome.total_cpu_ns,
        "total_wall_ns": outcome.total_wall_ns,
        "maxrss_kb": harness::max_rss_kb(),
        "documents": outcome.documents.iter().map(|d| json!({
            "name": d.name,
            "bytes": d.bytes,
            "min_cpu_ns": d.min_cpu_ns,
            "min_wall_ns": d.min_wall_ns,
        })).collect::<Vec<_>>(),
    })
}

fn arg(args: &[String], index: usize, name: &str) -> String {
    args.get(index).cloned().unwrap_or_else(|| {
        eprintln!("missing argument <{name}>");
        std::process::exit(2);
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(command) = args.get(1) else {
        eprintln!(
            "usage: parsanol-receipts <gen-fixtures|pack|parse-corpus|parse-file|incremental|recovery|mask> ..."
        );
        std::process::exit(2);
    };
    let result: Result<Value, String> = match command.as_str() {
        "gen-fixtures" => {
            let out = PathBuf::from(arg(&args, 2, "out-dir"));
            harness::generate_fixtures(&out).map(|()| json!({"out_dir": out.display().to_string()}))
        }
        "pack" => {
            let input = PathBuf::from(arg(&args, 2, "artifact.json"));
            let output = PathBuf::from(arg(&args, 3, "artifact.pargc"));
            harness::pack_artifact(&input, &output)
        }
        "parse-corpus" => {
            let artifact = PathBuf::from(arg(&args, 2, "artifact"));
            let entry = arg(&args, 3, "entry");
            let corpus = PathBuf::from(arg(&args, 4, "corpus-dir"));
            let rounds: usize = arg(&args, 5, "rounds").parse().unwrap_or(5);
            let engine = harness::Engine::parse(&arg(&args, 6, "engine")).unwrap_or_else(|| {
                eprintln!("engine must be vm|walker");
                std::process::exit(2);
            });
            harness::parse_corpus(&artifact, &entry, &corpus, rounds, engine)
                .map(|o| parse_outcome_json(&o))
        }
        "parse-file" => {
            let artifact = PathBuf::from(arg(&args, 2, "artifact"));
            let entry = arg(&args, 3, "entry");
            let input = PathBuf::from(arg(&args, 4, "input"));
            let rounds: usize = arg(&args, 5, "rounds").parse().unwrap_or(5);
            let engine = harness::Engine::parse(&arg(&args, 6, "engine")).unwrap_or_else(|| {
                eprintln!("engine must be vm|walker");
                std::process::exit(2);
            });
            harness::parse_file(&artifact, &entry, &input, rounds, engine)
                .map(|o| parse_outcome_json(&o))
        }
        "incremental" => {
            let artifact = PathBuf::from(arg(&args, 2, "artifact"));
            let trace = PathBuf::from(arg(&args, 3, "trace.json"));
            let source = PathBuf::from(arg(&args, 4, "source.json"));
            let identity = args.get(5).map(|s| s != "0").unwrap_or(true);
            harness::incremental_run(&artifact, &trace, &source, identity)
        }
        "recovery" => {
            let artifact = PathBuf::from(arg(&args, 2, "artifact"));
            let corrupted = PathBuf::from(arg(&args, 3, "corrupted-dir"));
            let manifest = PathBuf::from(arg(&args, 4, "manifest.json"));
            let rounds: usize = arg(&args, 5, "rounds").parse().unwrap_or(2);
            harness::recovery_run(&artifact, &corrupted, &manifest, rounds)
        }
        "mask" => {
            let artifact = PathBuf::from(arg(&args, 2, "artifact"));
            let entry = arg(&args, 3, "entry");
            let vocab_size: usize = arg(&args, 4, "vocab-size").parse().unwrap_or(32768);
            let steps: usize = arg(&args, 5, "steps").parse().unwrap_or(28);
            let rounds: usize = arg(&args, 6, "rounds").parse().unwrap_or(5);
            harness::mask_run(&artifact, &entry, vocab_size, steps, rounds)
        }
        other => Err(format!("unknown command: {other}")),
    };
    match result {
        Ok(value) => {
            println!(
                "{}",
                serde_json::to_string(&value).expect("receipt json serializes")
            );
        }
        Err(error) => {
            eprintln!("parsanol-receipts {command}: {error}");
            std::process::exit(1);
        }
    }
}
