use std::env;
use std::ffi::OsStr;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = env::args_os();
    let argv0 = args.next();

    if drawbar::is_git_shim_invocation(argv0.as_deref()) {
        return drawbar::shim::run(args);
    }

    let command = args.next();
    match command.as_deref().map(OsStr::to_string_lossy).as_deref() {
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
