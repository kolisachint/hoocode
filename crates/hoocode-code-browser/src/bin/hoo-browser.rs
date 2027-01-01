//! The helper on its own, for this crate's tests. What ships is the hoocode binary, which
//! runs the same code when it is started as `hoo-browser`.

fn main() {
    #[cfg(unix)]
    {
        let argv: Vec<String> = std::env::args().skip(1).collect();
        std::process::exit(hoocode_code_browser::run(&argv));
    }
}
