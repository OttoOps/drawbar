use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = env::args();
    let argv0 = args.next();

    if drawbar::is_git_shim_invocation(argv0.as_deref()) {
        eprintln!("drawbar: git shim mode is not implemented yet (see Phase 1 tracking issues)");
        return ExitCode::from(2);
    }

    match args.next().as_deref() {
        Some("--version" | "-V" | "version") => {
            println!("drawbar {}", drawbar::version());
            ExitCode::SUCCESS
        }
        None | Some("--help" | "-h" | "help") => {
            println!(
                "drawbar {} - system-wide Git shim and maintenance toolkit for concurrent coding agents\n\n\
                 Usage: drawbar <command>\n\n\
                 Commands:\n  \
                   version    Print version information\n  \
                   help       Print this help message",
                drawbar::version()
            );
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("drawbar: unknown command '{other}' (run `drawbar --help`)");
            ExitCode::from(2)
        }
    }
}
