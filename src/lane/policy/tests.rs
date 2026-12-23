use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

use super::super::tests::TempDir;

fn fixture() -> TempDir {
    let tmp = TempDir::new();
    fs::set_permissions(&tmp.0, fs::Permissions::from_mode(0o700)).unwrap();
    tmp
}

fn uid() -> u32 {
    rustix::process::getuid().as_raw()
}

fn write_marker(path: &Path) {
    fs::write(path, "").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn absence_is_standard_and_only_a_valid_permit_allows_local_work() {
    let tmp = fixture();
    let rule = tmp.0.join("boat-only");
    let permit = tmp.0.join("drawbar-local");
    write_marker(&permit);
    assert_eq!(read(&rule, &permit, uid()), Policy::Standard);
    write_marker(&rule);
    assert_eq!(read(&rule, &permit, uid()), Policy::Permit);
    fs::remove_file(&permit).unwrap();
    assert_eq!(read(&rule, &permit, uid()), Policy::Boat);
}

#[test]
fn malformed_markers_never_allow_local_work() {
    let tmp = fixture();
    let rule = tmp.0.join("boat-only");
    let permit = tmp.0.join("drawbar-local");
    write_marker(&rule);
    write_marker(&permit);
    for path in [&rule, &permit] {
        fs::write(path, "unexpected state").unwrap();
        assert_eq!(read(&rule, &permit, uid()), Policy::Boat);
        write_marker(path);
        fs::set_permissions(path, fs::Permissions::from_mode(0o620)).unwrap();
        assert_eq!(read(&rule, &permit, uid()), Policy::Boat);
        fs::remove_file(path).unwrap();
        fs::create_dir(path).unwrap();
        assert_eq!(read(&rule, &permit, uid()), Policy::Boat);
        fs::remove_dir(path).unwrap();
        let target = tmp.0.join("target");
        write_marker(&target);
        symlink(&target, path).unwrap();
        assert_eq!(read(&rule, &permit, uid()), Policy::Boat);
        fs::remove_file(&target).unwrap();
        assert_eq!(read(&rule, &permit, uid()), Policy::Boat);
        fs::remove_file(path).unwrap();
        write_marker(path);
    }
    assert_eq!(read(&rule, &permit, uid().wrapping_add(1)), Policy::Boat);
}

#[test]
fn malformed_runtime_directory_never_allows_local_work() {
    let tmp = fixture();
    let rule = tmp.0.join("boat-only");
    let runtime = tmp.0.join("runtime");
    let permit = runtime.join("drawbar-local");
    write_marker(&rule);
    assert_eq!(read(&rule, &permit, uid()), Policy::Boat);
    assert!(change_local(&rule, &permit, uid(), true).is_err());
    fs::create_dir(&runtime).unwrap();
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
    write_marker(&permit);
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(read(&rule, &permit, uid()), Policy::Boat);
    assert!(change_local(&rule, &permit, uid(), true).is_err());
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
    let link = tmp.0.join("runtime-link");
    symlink(&runtime, &link).unwrap();
    assert_eq!(read(&rule, &link.join("drawbar-local"), uid()), Policy::Boat);
}

#[test]
fn operator_changes_are_idempotent_and_runtime_cleanup_revokes_the_permit() {
    let tmp = fixture();
    let rule = tmp.0.join("boat-only");
    let runtime = tmp.0.join("runtime");
    fs::create_dir(&runtime).unwrap();
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
    let permit = runtime.join("drawbar-local");
    assert!(change_local(&rule, &permit, uid(), true).is_err());
    assert!(!permit.exists());
    write_marker(&rule);
    for _ in 0..2 {
        change_local(&rule, &permit, uid(), false).unwrap();
        assert_eq!(read(&rule, &permit, uid()), Policy::Boat);
    }
    for _ in 0..2 {
        change_local(&rule, &permit, uid(), true).unwrap();
        assert_eq!(read(&rule, &permit, uid()), Policy::Permit);
        assert_eq!(fs::metadata(&permit).unwrap().mode() & 0o777, 0o600);
    }
    change_local(&rule, &permit, uid(), false).unwrap();
    assert!(!permit.exists());
    change_local(&rule, &permit, uid(), true).unwrap();
    fs::remove_dir_all(&runtime).unwrap();
    assert_eq!(read(&rule, &permit, uid()), Policy::Boat);
}

#[test]
fn local_permission_belongs_to_one_installation_and_expires_with_its_marker() {
    let tmp = fixture();
    let rule = tmp.0.join("boat-only");
    let other = tmp.0.join("another-rule");
    let legacy = tmp.0.join("drawbar-local");
    write_marker(&legacy);
    write_marker(&rule);
    write_marker(&other);
    assert_eq!(installed(&rule, &tmp.0, uid()), Policy::Boat);
    let permit = permit_path(&rule, &tmp.0).unwrap();
    change_local(&rule, &permit, uid(), true).unwrap();
    assert_eq!(installed(&rule, &tmp.0, uid()), Policy::Permit);
    assert_eq!(installed(&other, &tmp.0, uid()), Policy::Boat);
    fs::rename(&rule, tmp.0.join("old-rule")).unwrap();
    write_marker(&rule);
    assert_eq!(installed(&rule, &tmp.0, uid()), Policy::Boat);
    assert!(permit.exists() && legacy.exists());
}

#[test]
fn enabling_local_access_preserves_malformed_existing_state() {
    let tmp = fixture();
    let rule = tmp.0.join("boat-only");
    let permit = tmp.0.join("drawbar-local");
    write_marker(&rule);
    fs::write(&permit, "malformed").unwrap();
    assert!(change_local(&rule, &permit, uid(), true).is_err());
    assert_eq!(fs::read_to_string(&permit).unwrap(), "malformed");
    change_local(&rule, &permit, uid(), false).unwrap();
    assert_eq!(read(&rule, &permit, uid()), Policy::Boat);
}

fn process(proc: &Path, pid: u32, parent: u32, comm: &str, args: &[&str]) {
    let dir = proc.join(pid.to_string());
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("stat"), format!("{pid} ({comm}) S {parent} 20 20 34816 20 0 0 0 0 0 0 0 0 0 0 0 1 0 100\n"))
        .unwrap();
    fs::write(dir.join("cmdline"), format!("{}\0", args.join("\0"))).unwrap();
    fs::write(dir.join("cgroup"), "0::/user.slice/user-1000.slice/session-1.scope\n").unwrap();
}

fn terminal() -> TempDir {
    let tmp = fixture();
    process(&tmp.0, 30, 20, "drawbar", &["/opt/drawbar/drawbar"]);
    process(&tmp.0, 20, 10, "zsh", &["/bin/zsh"]);
    process(&tmp.0, 10, 1, "gnome-terminal-", &["/usr/bin/gnome-terminal-server"]);
    process(&tmp.0, 1, 0, "systemd", &["/sbin/init"]);
    tmp
}

#[test]
fn ordinary_terminal_and_dev_server_ancestry_are_not_agents() {
    let tmp = terminal();
    assert_eq!(session(&tmp.0, 30, Policy::Boat, |_| None), Some(false));
    for args in [
        vec!["node", "/work/app/server.js", "claude"],
        vec!["node", "--conditions", "development", "server.js"],
        vec!["node", "-e", "console.log('codex')"],
        vec!["python3", "-m", "http.server"],
        vec!["bash", "-c", "gemini"],
        vec!["npm", "run", "dev"],
    ] {
        process(&tmp.0, 20, 10, args[0], &args);
        assert_eq!(session(&tmp.0, 30, Policy::Boat, |_| None), Some(false), "{args:?}");
    }
}

#[test]
fn detached_user_services_use_agent_routing_even_without_an_agent_parent() {
    let tmp = terminal();
    process(&tmp.0, 20, 1, "systemd", &["/usr/lib/systemd/systemd", "--user"]);
    let stat = tmp.0.join("30/stat");
    fs::write(&stat, fs::read_to_string(&stat).unwrap().replace("34816", "0")).unwrap();
    assert_eq!(session(&tmp.0, 30, Policy::Boat, |_| None), Some(true));
    assert_eq!(session(&tmp.0, 30, Policy::Permit, |_| None), Some(true));
    assert_eq!(session(&tmp.0, 30, Policy::Standard, |_| None), Some(false));
}

#[test]
fn common_harness_ancestors_are_recognized_without_environment_markers() {
    let tmp = terminal();
    for args in [
        vec!["/usr/bin/claude"],
        vec!["/usr/bin/codex"],
        vec!["/usr/bin/gemini"],
        vec!["/usr/bin/opencode"],
        vec!["/usr/bin/cursor-agent"],
        vec!["node", "/opt/node_modules/@anthropic-ai/claude-code/cli.js"],
        vec!["node", "--no-warnings", "/opt/node_modules/@openai/codex/bin/codex.js"],
        vec!["node", "--conditions", "development", "/opt/node_modules/@anthropic-ai/claude-code/cli.js"],
        vec!["node", "-C", "production", "--", "/opt/node_modules/@openai/codex/bin/codex.js"],
        vec!["node", "--require", "/opt/helper.js", "/opt/node_modules/@google/gemini-cli/dist/index.js"],
        vec!["bun", "/opt/node_modules/opencode-ai/bin/opencode"],
        vec!["python3", "-m", "aider"],
    ] {
        process(&tmp.0, 20, 10, "launcher", &args);
        assert_eq!(session(&tmp.0, 30, Policy::Boat, |_| None), Some(true), "{args:?}");
    }
    process(&tmp.0, 20, 10, "claude", &["/opt/versions/1.2.3"]);
    assert_eq!(session(&tmp.0, 30, Policy::Boat, |_| None), Some(true));
    process(&tmp.0, 20, 10, "node", &["node", "--unknown-flag", "value", "script.js"]);
    assert_eq!(session(&tmp.0, 30, Policy::Boat, |_| None), None);
}

#[test]
fn environment_markers_identify_agents_but_empty_or_unrelated_values_do_not() {
    let tmp = terminal();
    for marker in [
        "CLAUDECODE",
        "T3CODE_THREAD_ID",
        "CODEX_THREAD_ID",
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_CODE_ENTRYPOINT",
        "CODEX_SESSION_ID",
        "GEMINI_CLI",
        "CURSOR_AGENT",
    ] {
        assert_eq!(session(&tmp.0, 30, Policy::Boat, |key| (key == marker).then(|| "active".into())), Some(true));
        assert_eq!(session(&tmp.0, 30, Policy::Boat, |key| (key == marker).then(OsString::new)), Some(false));
    }
    assert_eq!(session(&tmp.0, 30, Policy::Boat, |key| (key == "TERM").then(|| "xterm".into())), Some(false));
}

#[test]
fn agent_slice_is_recognized_as_a_component_in_v1_and_v2_cgroups() {
    let tmp = terminal();
    for cgroup in [
        "0::/user.slice/app-t3code-agents.slice/worker.scope\n",
        "0::/app-t3code-agents.slice\n",
        "5:cpu,cpuacct:/user.slice/app-t3code-agents.slice/worker.scope\n1:name=systemd:/user.slice\n",
    ] {
        fs::write(tmp.0.join("30/cgroup"), cgroup).unwrap();
        assert_eq!(session(&tmp.0, 30, Policy::Boat, |_| None), Some(true));
    }
    assert_eq!(cgroup_is_agent("0::/app-t3code-agents.slice-backup/work\n"), Some(false));
}

#[test]
fn missing_or_malformed_session_records_are_unknown() {
    for file in ["30/stat", "30/cgroup", "20/stat", "20/cmdline"] {
        let tmp = terminal();
        fs::write(tmp.0.join(file), "malformed").unwrap();
        assert_eq!(session(&tmp.0, 30, Policy::Boat, |_| None), None, "{file}");
        fs::remove_file(tmp.0.join(file)).unwrap();
        assert_eq!(session(&tmp.0, 30, Policy::Boat, |_| None), None, "{file}");
    }
    let tmp = terminal();
    process(&tmp.0, 20, 20, "zsh", &["zsh"]);
    assert_eq!(session(&tmp.0, 30, Policy::Boat, |_| None), None);
    process(&tmp.0, 20, 0, "zsh", &["zsh"]);
    assert_eq!(session(&tmp.0, 30, Policy::Boat, |_| None), None);
}

#[test]
fn terminal_context_requires_a_controlling_terminal_and_foreground_group() {
    let tmp = terminal();
    let mut p = Process::read(&tmp.0, 30).unwrap();
    assert!(p.in_foreground());
    p.tty = 0;
    assert!(!p.in_foreground());
    p.tty = 34816;
    p.foreground = 99;
    assert!(!p.in_foreground());
    p.group = 0;
    p.foreground = 0;
    assert!(!p.in_foreground());
    process(&tmp.0, 30, 20, "a ) name", &["drawbar"]);
    assert_eq!(Process::read(&tmp.0, 30).unwrap().command, "a ) name");
}

#[test]
fn agents_cannot_change_local_access_and_invalid_arguments_are_rejected() {
    for action in ["on", "off"] {
        assert_eq!(Policy::Boat.local([OsString::from(action)].into_iter(), true), ExitCode::from(77));
    }
    assert_eq!(Policy::Boat.local([OsString::from("invalid")].into_iter(), true), ExitCode::from(2));
    assert_eq!(
        Policy::Boat.local([OsString::from("on"), OsString::from("extra")].into_iter(), true),
        ExitCode::from(2)
    );
}

#[test]
fn operator_changes_need_complete_interactive_non_agent_context() {
    let tmp = terminal();
    let p = Process::read(&tmp.0, 30).unwrap();
    assert!(operator_context(1000, 1000, [true; 3], false, Some(&p)));
    assert!(!operator_context(1000, 1001, [true; 3], false, Some(&p)));
    assert!(!operator_context(1000, 1000, [true; 3], true, Some(&p)));
    assert!(!operator_context(1000, 1000, [true; 3], false, None));
    for terminals in [[false, true, true], [true, false, true], [true, true, false]] {
        assert!(!operator_context(1000, 1000, terminals, false, Some(&p)));
    }
}
