//! parsanol-rs#1032: the frontend compile recurses over rule trees; on 1.8.17
//! the EXPRESS grammar compile overflowed a 1 MiB main-thread stack (Windows).
//! The recursive walk keeps one small frame per level: this rule chain is long
//! enough to have overflowed 1 MiB before the per-kind frame split.

fn chained_grammar(chain: usize) -> String {
    let mut src = String::from("grammar Deep version \"1.0.0\" edition 2 {\n");
    src.push_str("  entry main: r0\n");
    for i in 0..chain {
        src.push_str(&format!("  r{i} = r{} \"a\"\n", i + 1));
    }
    src.push_str(&format!("  r{chain} = \"x\"\n}}\n"));
    src
}

#[test]
fn frontend_compile_fits_a_one_mib_stack() {
    let source = chained_grammar(60);
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            let parsed = parsanol::parg::frontend::parser::parse_grammar(&source).expect("parse");
            let tables = parsanol::parg::frontend::compile::Tables::default();
            let mut compiler = parsanol::parg::frontend::compile::compiler_for(
                &parsed.document,
                &tables,
                &parsed.atomic_rules,
            )
            .expect("compiler");
            let grammar = compiler.compile_entry_grammar("r0").expect("compile entry");
            assert!(!grammar.atoms.is_empty());
        })
        .expect("spawn")
        .join()
        .expect("join");
}
