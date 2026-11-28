fn main() -> std::process::ExitCode {
    let mut args: Vec<String> = std::env::args().collect();
    if args.len() >= 2 && args[1] == "qpass" {
        args.remove(1);
    }
    cargo_qpass::cli::main_from(args)
}
