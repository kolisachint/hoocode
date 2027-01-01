//! `hoocode` binary entry point. Everything lives in `hoocode-code-cli`.

fn main() {
    let mut args = std::env::args();
    let program = args.next().unwrap_or_default();
    let argv: Vec<String> = args.collect();
    // The built-in browser runs in a process of its own: this binary, started by another name.
    let code = hoocode_code_cli::run_as_helper(&program, &argv)
        .unwrap_or_else(|| hoocode_code_cli::main(&argv));
    std::process::exit(code);
}
