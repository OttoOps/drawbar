//! Git's global options: find the subcommand the way git's own option parser does, keep the flags
//! that pick the repository, and classify whether the command rewrites state shared by worktrees.

use std::ffi::{OsStr, OsString};

/// Whether a command must hold the per-repo lease while git runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lease {
    /// Rewrites refs or packs shared by every worktree of the repository.
    Leased,
    Unleased,
}

/// A git command line split at its subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation<'a> {
    /// The subcommand's index in the arguments and its name. `-h`/`--help` and `-v`/`--version`
    /// in that position name `help` and `version`, as git reads them. `None` when git would stop
    /// before running a command: no arguments left, an unknown option, a flag missing its value,
    /// or a flag such as `--exec-path` that prints and exits.
    pub subcommand: Option<(usize, &'a OsStr)>,
    /// The global flags that choose the repository and its config (`-C`, `-c`, `--git-dir`,
    /// `--work-tree`, `--bare`, `--config-env`), in order and as the caller spelled them, so
    /// another git can run in the same repository context.
    pub context: Vec<&'a OsStr>,
    pub lease: Lease,
}

impl Invocation<'_> {
    /// The subcommand's name, when there is one.
    #[must_use]
    pub fn name(&self) -> Option<&OsStr> {
        self.subcommand.map(|(_, name)| name)
    }
}

enum Global {
    Subcommand(&'static str),
    Switch { context: bool },
    Value { context: bool },
    Stops,
    Operand,
}

/// Parses git's global flags up to the subcommand. Arguments after the subcommand are left alone.
#[must_use]
pub fn parse(args: &[OsString]) -> Invocation<'_> {
    let mut context = Vec::new();
    let mut i = 0;
    let subcommand = loop {
        let Some(arg) = args.get(i) else { break None };
        match global(arg.as_encoded_bytes()) {
            Global::Operand => break Some((i, arg.as_os_str())),
            Global::Subcommand(name) => break Some((i, OsStr::new(name))),
            Global::Stops => break None,
            Global::Switch { context: keep } => {
                if keep {
                    context.push(arg.as_os_str());
                }
                i += 1;
            }
            Global::Value { context: keep } => {
                let Some(value) = args.get(i + 1) else { break None };
                if keep {
                    context.extend([arg.as_os_str(), value.as_os_str()]);
                }
                i += 2;
            }
        }
    };
    let lease = match subcommand {
        Some((at, name)) => classify(name.as_encoded_bytes(), &args[at + 1..]),
        None => Lease::Unleased,
    };
    Invocation { subcommand, context, lease }
}

fn global(arg: &[u8]) -> Global {
    if !arg.starts_with(b"-") {
        return Global::Operand;
    }
    match arg {
        b"-h" | b"--help" => return Global::Subcommand("help"),
        b"-v" | b"--version" => return Global::Subcommand("version"),
        b"-C" | b"-c" | b"--git-dir" | b"--work-tree" | b"--config-env" => return Global::Value { context: true },
        b"--namespace" | b"--super-prefix" | b"--attr-source" | b"--shallow-file" => {
            return Global::Value { context: false };
        }
        b"--bare" => return Global::Switch { context: true },
        b"-p"
        | b"--paginate"
        | b"-P"
        | b"--no-pager"
        | b"--no-replace-objects"
        | b"--literal-pathspecs"
        | b"--no-literal-pathspecs"
        | b"--glob-pathspecs"
        | b"--noglob-pathspecs"
        | b"--icase-pathspecs"
        | b"--no-optional-locks"
        | b"--no-lazy-fetch"
        | b"--no-advice" => return Global::Switch { context: false },
        _ => {}
    }
    let name = arg.split(|&b| b == b'=').next().unwrap_or(arg);
    let joined = name.len() < arg.len();
    match name {
        b"--git-dir" | b"--work-tree" | b"--config-env" if joined => Global::Switch { context: true },
        b"--namespace" | b"--super-prefix" | b"--attr-source" | b"--exec-path" if joined => {
            Global::Switch { context: false }
        }
        _ => Global::Stops,
    }
}

fn classify(name: &[u8], rest: &[OsString]) -> Lease {
    let action = || rest.iter().map(|a| a.as_encoded_bytes()).find(|a| !a.starts_with(b"-"));
    let leased = match name {
        b"fetch" | b"pull" | b"gc" | b"maintenance" | b"repack" | b"pack-refs" | b"prune" => true,
        b"remote" => matches!(action(), Some(b"prune" | b"update")),
        b"worktree" => action() == Some(b"prune"),
        _ => false,
    };
    if leased { Lease::Leased } else { Lease::Unleased }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn argv(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn sub(args: &[&str]) -> Option<(usize, String)> {
        parse(&argv(args)).subcommand.map(|(i, name)| (i, name.to_str().unwrap().to_owned()))
    }

    fn at(i: usize, name: &str) -> Option<(usize, String)> {
        Some((i, name.to_owned()))
    }

    fn context(args: &[&str]) -> Vec<String> {
        parse(&argv(args)).context.iter().map(|a| a.to_str().unwrap().to_owned()).collect()
    }

    fn lease(args: &[&str]) -> Lease {
        parse(&argv(args)).lease
    }

    #[test]
    fn switches_take_no_value() {
        for flag in [
            "-p",
            "--paginate",
            "-P",
            "--no-pager",
            "--no-replace-objects",
            "--bare",
            "--literal-pathspecs",
            "--no-literal-pathspecs",
            "--glob-pathspecs",
            "--noglob-pathspecs",
            "--icase-pathspecs",
            "--no-optional-locks",
            "--no-lazy-fetch",
            "--no-advice",
        ] {
            assert_eq!(sub(&[flag, "status"]), at(1, "status"), "{flag}");
        }
    }

    #[test]
    fn value_flags_take_the_next_argument() {
        for flag in [
            "-C",
            "-c",
            "--git-dir",
            "--work-tree",
            "--namespace",
            "--config-env",
            "--super-prefix",
            "--attr-source",
            "--shallow-file",
        ] {
            assert_eq!(sub(&[flag, "fetch", "status"]), at(2, "status"), "{flag}");
        }
    }

    #[test]
    fn long_value_flags_also_take_a_joined_value() {
        for flag in [
            "--git-dir=.git",
            "--work-tree=/src/widgets",
            "--namespace=acme",
            "--config-env=core.editor=EDITOR",
            "--super-prefix=sub/",
            "--attr-source=HEAD",
            "--exec-path=/opt/acme/libexec",
            "--git-dir=",
        ] {
            assert_eq!(sub(&[flag, "status"]), at(1, "status"), "{flag}");
        }
    }

    #[test]
    fn config_flag_accepts_every_value_form_git_does() {
        for value in ["gc.auto=5", "core.bare", "user.name=", "a.b=c=d", "=x", ""] {
            assert_eq!(sub(&["-c", value, "fetch"]), at(2, "fetch"), "{value:?}");
        }
    }

    #[test]
    fn short_value_flags_are_split_only() {
        assert_eq!(sub(&["-Cwidgets", "status"]), None);
        assert_eq!(sub(&["-cgc.auto=0", "status"]), None);
        assert_eq!(sub(&["--shallow-file=x", "status"]), None);
    }

    #[test]
    fn missing_values_and_unknown_flags_stop_before_any_subcommand() {
        for args in
            [&["-C"][..], &["-c"], &["--git-dir"], &["-p", "--work-tree"], &["--frobnicate", "fetch"], &["--", "fetch"]]
        {
            assert_eq!(sub(args), None, "{args:?}");
        }
    }

    #[test]
    fn flags_that_print_and_exit_have_no_subcommand() {
        for flag in ["--exec-path", "--html-path", "--man-path", "--info-path", "--list-cmds=main,others"] {
            assert_eq!(sub(&[flag, "fetch"]), None, "{flag}");
        }
        assert_eq!(sub(&["--list-cmds", "fetch"]), None);
    }

    #[test]
    fn no_arguments_or_only_flags_means_no_subcommand() {
        assert_eq!(sub(&[]), None);
        assert_eq!(sub(&["-p", "--bare", "-C", "widgets"]), None);
    }

    #[test]
    fn help_and_version_flags_are_subcommands() {
        assert_eq!(sub(&["-h"]), at(0, "help"));
        assert_eq!(sub(&["--help", "fetch"]), at(0, "help"));
        assert_eq!(sub(&["-C", "widgets", "-v"]), at(2, "version"));
        assert_eq!(sub(&["--version"]), at(0, "version"));
        assert_eq!(lease(&["--help", "fetch"]), Lease::Unleased);
    }

    #[test]
    fn arguments_after_the_subcommand_are_left_alone() {
        let args = ["log", "-C", "x", "--git-dir=y", "-c", "gc"];
        assert_eq!(sub(&args), at(0, "log"));
        assert!(context(&args).is_empty());
    }

    #[test]
    fn keeps_repository_context_flags_in_order() {
        let args = [
            "-C",
            "widgets",
            "-p",
            "-c",
            "core.bare",
            "--namespace",
            "acme",
            "--git-dir=.git",
            "--work-tree",
            "/src/widgets",
            "--bare",
            "--config-env",
            "core.editor=EDITOR",
            "--config-env=user.name=NAME",
            "--attr-source=HEAD",
            "fetch",
            "-C",
            "ignored",
        ];
        assert_eq!(
            context(&args),
            [
                "-C",
                "widgets",
                "-c",
                "core.bare",
                "--git-dir=.git",
                "--work-tree",
                "/src/widgets",
                "--bare",
                "--config-env",
                "core.editor=EDITOR",
                "--config-env=user.name=NAME",
            ]
        );
    }

    #[test]
    fn values_are_kept_byte_for_byte() {
        let raw = OsString::from_vec(b"caf\xff".to_vec());
        let args = vec![OsString::from("-C"), raw.clone(), OsString::from("fetch")];
        let parsed = parse(&args);
        assert_eq!(parsed.context, [OsStr::new("-C"), raw.as_os_str()]);
        assert_eq!(parsed.name(), Some(OsStr::new("fetch")));
        assert_eq!(parsed.lease, Lease::Leased);
    }

    #[test]
    fn shared_state_commands_are_leased() {
        for name in ["fetch", "pull", "gc", "maintenance", "repack", "pack-refs", "prune"] {
            assert_eq!(lease(&[name]), Lease::Leased, "{name}");
            assert_eq!(lease(&["-C", "widgets", "-c", "a.b=c", name, "--all"]), Lease::Leased, "{name}");
        }
    }

    #[test]
    fn remote_and_worktree_are_leased_only_for_their_pruning_actions() {
        for args in [
            &["remote", "prune", "origin"][..],
            &["remote", "update"],
            &["remote", "-v", "update", "--prune"],
            &["remote", "--verbose", "prune", "-n", "origin"],
            &["--git-dir=.git", "worktree", "prune", "--expire", "now"],
        ] {
            assert_eq!(lease(args), Lease::Leased, "{args:?}");
        }
        for args in [
            &["remote"][..],
            &["remote", "-v"],
            &["remote", "add", "prune", "https://example.com/acme/widgets.git"],
            &["remote", "set-url", "origin", "update"],
            &["remote", "show", "origin"],
            &["worktree"],
            &["worktree", "add", "prune"],
            &["worktree", "list"],
            &["worktree", "remove", "prune"],
        ] {
            assert_eq!(lease(args), Lease::Unleased, "{args:?}");
        }
    }

    #[test]
    fn other_commands_are_unleased() {
        for args in [
            &["status"][..],
            &["diff"],
            &["rev-parse", "--git-common-dir"],
            &["commit", "-m", "fetch"],
            &["add", "gc"],
            &["help", "fetch"],
            &["-C", "fetch", "status"],
            &["-c", "gc", "log"],
            &[],
            &["--frobnicate", "fetch"],
        ] {
            assert_eq!(lease(args), Lease::Unleased, "{args:?}");
        }
    }
}
