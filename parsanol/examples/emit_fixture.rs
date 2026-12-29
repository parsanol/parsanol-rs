//! Temporary fixture emitter (not committed): compiles a PARG source file
//! through the Rust frontend and writes the envelope JSON.

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let source = std::fs::read_to_string(&args[1]).expect("read source");
    let envelope = parsanol::parg::frontend::envelope::compile_source(&source)
        .expect("grammar compiles");
    std::fs::write(&args[2], serde_json::to_string_pretty(&envelope).unwrap()).unwrap();
    eprintln!("wrote {}", args[2]);
}
