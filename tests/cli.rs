use std::process::{Command, Output};

fn conc(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_conc"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn help_requires_no_privileges() {
    let output = conc(&["--help"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("run ROOTFS [--config FILE] --"));
}

#[test]
fn planning_does_not_require_a_live_rootfs() {
    let output = conc(&["plan", "/does/not/exist", "--", "/app"]);
    assert!(output.status.success());
    let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(plan[0]["operation"], "clone3");
    assert_eq!(plan[1]["target"], "/proc");
    assert_eq!(plan[2]["target"], "/does/not/exist");
}

#[test]
fn rejects_ambiguous_commands_before_setup() {
    for args in [
        &[][..],
        &["run", "rootfs", "--"],
        &["run", "rootfs", "/bin/sh"],
        &["run", "rootfs", "--", "sh"],
        &["run", "", "--", "/bin/sh"],
    ] {
        let output = conc(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn never_falls_back_to_running_on_the_host() {
    let output = conc(&["run", "/", "--", "/bin/echo", "must not run"]);
    assert_eq!(output.status.code(), Some(125));
    assert!(output.stdout.is_empty());
    let message = String::from_utf8_lossy(&output.stderr);
    #[cfg(target_os = "linux")]
    assert!(message.contains("rootfs"));
    #[cfg(not(target_os = "linux"))]
    assert!(message.contains("Linux"));
}
