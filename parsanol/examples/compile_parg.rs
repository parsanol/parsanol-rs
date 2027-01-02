//! Compile PARG source strings to artifact envelopes (rs#1229 receipt
//! tooling): reads a jobs JSON array `[{"name": "...", "source": "..."}]`
//! and writes `<out-dir>/<name>.json` per job.
//!
//!   cargo run -p parsanol --example compile_parg -- <jobs.json> <out-dir>

use std::fs;
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        panic!("usage: compile_parg <jobs.json> <out-dir>");
    }
    let jobs: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&args[1]).expect("jobs file")).expect("jobs json");
    let out = Path::new(&args[2]);
    fs::create_dir_all(out).expect("out dir");
    let mut compiled = 0usize;
    let mut failed = 0usize;
    for job in jobs.as_array().expect("jobs array") {
        let name = job["name"].as_str().expect("job name");
        let source = job["source"].as_str().expect("job source");
        match parsanol::parg::frontend::envelope::compile_source(source) {
            Ok(envelope) => {
                let text = serde_json::to_string(&envelope).expect("envelope serializes");
                fs::write(out.join(format!("{name}.json")), text).expect("artifact write");
                compiled += 1;
            }
            Err(error) => {
                eprintln!("{name}: compile failed: {error}");
                failed += 1;
            }
        }
    }
    println!(
        "compiled {compiled} artifacts ({failed} failed) into {}",
        out.display()
    );
}
