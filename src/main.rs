use std::env;
use std::ffi::OsStr;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = env::args_os();
    let argv0 = args.next();

    if drawbar::is_git_shim_invocation(argv0.as_deref()) {
        return drawbar::shim::run(args);
    }
    if let Some(script) = drawbar::lane::script_for(argv0.as_deref()) {
        return drawbar::lane::run(script, args);
    }
    if drawbar::is_boat_shim_invocation(argv0.as_deref()) {
        return boat_shim(args);
    }

    let command = args.next();
    match command.as_deref().map(OsStr::to_string_lossy).as_deref() {
        #[cfg(target_os = "linux")]
        Some("agents") => drawbar::lane::agents::run(args),
        Some("bench") => drawbar::bench::run(args),
        Some("build-git") => drawbar::build_git::run(args),
        Some("daemon") => drawbar::daemon::run(args),
        Some("doctor") => drawbar::doctor::run(args),
        Some("gc-daemons") => gc_daemons(args),
        Some("install") => drawbar::install::run_install(args),
        Some("uninstall") => drawbar::install::run_uninstall(args),
        Some("maintenance") => drawbar::maintenance::run(args),
        Some("pool") => pool(args),
        Some("status") => drawbar::status::run(args),
        Some("update" | "upgrade") => drawbar::update::run(args),
        Some("worktree") => drawbar::worktree::run(args),
        Some("components") if args.next().as_deref() == Some(OsStr::new("--json")) && args.next().is_none() => {
            println!(
                "{}",
                serde_json::json!({
                    "schema": 1,
                    "version": drawbar::version(),
                    "capabilities": ["install-plan", "strict-update", "bound-source", "doctor"],
                })
            );
            ExitCode::SUCCESS
        }
        Some("--version" | "-V" | "version") => {
            println!("drawbar {}", drawbar::version());
            ExitCode::SUCCESS
        }
        None | Some("--help" | "-h" | "help") => {
            println!(
                "drawbar {} - system-wide Git shim and maintenance toolkit for concurrent coding agents\n\n\
                 Usage: drawbar <command>\n\n\
                 Commands:\n  \
                   agents      Show or enable Boat routing for agent builds and browser tests on Linux\n  \
                   bench       Time git run through the shim against the real git, and report the overhead\n  \
                   build-git   Build Git from the official source tarball into ~/.local/opt\n  \
                   daemon      Run drawbard, which shares one git fetch among equivalent concurrent fetches\n  \
                   doctor      Check the install, PATH, git config and repositories, with a fix for each problem\n  \
                   gc-daemons  Stop orphaned, unneeded or idle git fsmonitor--daemon processes\n  \
                   install     Install drawbar as ~/.local/bin/git and ~/.local/bin/drawbar, and the cargo lane on Linux\n  \
                   maintenance Run git maintenance in each registered repository under its lease\n  \
                   pool        Hand out, take back and reap the machine-wide pool of boat sandboxes\n  \
                   status      Report the install, the real git, the config and the current repo's fsmonitor\n  \
                   uninstall   Remove what install added and put back what it replaced\n  \
                   update      Install the latest release in place, or check for one with --check (alias: upgrade)\n  \
                   version     Print version information\n  \
                   worktree    Audit linked worktrees, and prune the clean ones\n  \
                   help        Print this help message",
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

#[cfg(target_os = "linux")]
fn gc_daemons(args: env::ArgsOs) -> ExitCode {
    drawbar::gc_daemons::run(args)
}

#[cfg(not(target_os = "linux"))]
fn gc_daemons(_args: env::ArgsOs) -> ExitCode {
    eprintln!("drawbar: gc-daemons reads Linux /proc and is not supported on this platform");
    ExitCode::FAILURE
}

#[cfg(target_os = "linux")]
fn boat_shim(args: env::ArgsOs) -> ExitCode {
    drawbar::pool::shim::run(args)
}

#[cfg(not(target_os = "linux"))]
fn boat_shim(_args: env::ArgsOs) -> ExitCode {
    eprintln!("drawbar: the boat shim needs Linux and is not supported on this platform");
    ExitCode::FAILURE
}

#[cfg(target_os = "linux")]
fn pool(args: env::ArgsOs) -> ExitCode {
    drawbar::pool::run(args)
}

#[cfg(not(target_os = "linux"))]
fn pool(_args: env::ArgsOs) -> ExitCode {
    eprintln!("drawbar: the boat pool needs Linux and is not supported on this platform");
    ExitCode::FAILURE
}
