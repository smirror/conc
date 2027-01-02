use super::*;

#[test]
fn reserved_exit_confirmation_depends_on_kill_injection() -> io::Result<()> {
    let case: Case = serde_json::from_value(json!({
        "command":["/test"], "config":{"timeout_ms":100},
        "termination":{"kind":"kill","after_ms":5}, "expect":{"exit":137}
    }))?;
    for injected in [false, true] {
        let root = std::env::temp_dir().join(format!(
            "tera-confirmation-{}-{injected}",
            std::process::id()
        ));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let dir = root.join("0001");
        fs::create_dir(&dir)?;
        let mut journal = Journal::start(&root, 1)?;
        save(dir.join("case.json"), &case)?;
        save(dir.join("config.json"), &case.config)?;
        let observation =
            json!({"signal":null,"injected":injected,"timed_out":false,"oom_kill":null});
        save(dir.join("observation.json"), &observation)?;
        File::create_new(dir.join("stdout"))?;
        File::create_new(dir.join("stderr"))?;
        // No branch descriptor: even a confirmed exit cannot pass inspection.
        let pending = Pending::Prepared(Ok((
            supervise::Outcome {
                status: Ok(127),
                recovery: Ok(None),
            },
            None,
        )));
        finish(
            pending,
            &dir,
            &case,
            None,
            &Ok(false),
            Some(&mut journal),
            None,
        )
        .unwrap_err();
        journal.finish(&root, None)?;
        let report = load(&dir)?;
        let view = crate::journal::test_view(&root)?;
        assert_eq!(view["complete"], false);
        let rows = &view["events"];
        if injected {
            // A voluntary reserved exit after injection is ambiguous. The raw
            // observation survives, but cannot confirm application execution.
            assert!(report["trial_error"].is_string());
            assert!(report.get("exit").is_none());
            assert!(report.get("executed").is_none());
            assert!(report.get("termination").is_none());
            assert_eq!(
                serde_json::from_reader::<_, Value>(File::open(dir.join("observation.json"))?)?,
                observation
            );
            assert_eq!(rows[3]["outcome"], "unknown");
            assert_eq!(rows[4]["outcome"], "unknown");
            assert!(rows[4].get("exit").is_none());
            assert_eq!(rows[5]["outcome"], "not_run");
        } else {
            assert!(report.get("trial_error").is_none());
            assert_eq!(report["exit"], 127);
            assert_eq!(report["executed"], true);
            assert_eq!(report["termination"], observation);
            assert!(report["inspection_error"]
                .as_str()
                .unwrap()
                .contains("branch diff failed"));
            assert_eq!(rows[3]["outcome"], "ok");
            assert_eq!(rows[4]["outcome"], "ok");
            assert_eq!(rows[4]["exit"], 127);
            assert_eq!(rows[5]["outcome"], "error");
            assert_eq!(rows[5]["missing"], "inspection_error");
        }
        fs::remove_dir_all(root)?;
    }
    Ok(())
}
