//! Static integrity tests for `packaging/windows/nsis/verve.nsi`.
//!
//! Verifies macro/control-flow balance, exact two-phase `.new`/`.old` file-list symmetry across
//! staging, commit, cleanup, and strict reverse-order rollback, plus `--no-start` service upgrade
//! and failure `LaunchVerveAsUser` relaunch guarantees even in environments without `makensis`.

use std::collections::BTreeSet;
use std::path::PathBuf;

fn load_nsis_script() -> String {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script_path = manifest_dir
        .join("..")
        .join("..")
        .join("packaging")
        .join("windows")
        .join("nsis")
        .join("verve.nsi");
    std::fs::read_to_string(&script_path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", script_path.display()))
}

fn split_quoted_args(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in line.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[test]
fn nsis_script_macros_and_control_blocks_are_balanced() {
    let script = load_nsis_script();
    let mut defined_macros = BTreeSet::new();
    let mut macro_depth = 0isize;
    let mut func_depth = 0isize;
    let mut section_depth = 0isize;
    let mut if_depth = 0isize;
    let mut loop_depth = 0isize;

    for (idx, raw_line) in script.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        let line_no = idx + 1;

        if let Some(rest) = line.strip_prefix("!macro ") {
            let name = rest.split_whitespace().next().unwrap_or("");
            assert!(!name.is_empty(), "line {line_no}: empty !macro declaration");
            assert!(
                defined_macros.insert(name.to_owned()),
                "line {line_no}: duplicate !macro '{name}'"
            );
            macro_depth += 1;
        } else if line == "!macroend" {
            macro_depth -= 1;
            assert!(macro_depth >= 0, "line {line_no}: unmatched !macroend");
        } else if line.starts_with("Function ") {
            func_depth += 1;
        } else if line == "FunctionEnd" {
            func_depth -= 1;
            assert!(func_depth >= 0, "line {line_no}: unmatched FunctionEnd");
        } else if line.starts_with("Section ") {
            section_depth += 1;
        } else if line == "SectionEnd" {
            section_depth -= 1;
            assert!(section_depth >= 0, "line {line_no}: unmatched SectionEnd");
        } else if line.starts_with("${If}") || line.starts_with("${IfNot}") {
            if_depth += 1;
        } else if line == "${EndIf}" {
            if_depth -= 1;
            assert!(if_depth >= 0, "line {line_no}: unmatched ${{EndIf}}");
        } else if line.starts_with("${DoWhile}") {
            loop_depth += 1;
        } else if line == "${Loop}" {
            loop_depth -= 1;
            assert!(loop_depth >= 0, "line {line_no}: unmatched ${{Loop}}");
        }
    }

    assert_eq!(macro_depth, 0, "unclosed !macro block");
    assert_eq!(func_depth, 0, "unclosed Function block");
    assert_eq!(section_depth, 0, "unclosed Section block");
    assert_eq!(if_depth, 0, "unclosed ${{If}}/${{IfNot}} block");
    assert_eq!(loop_depth, 0, "unclosed ${{DoWhile}} block");

    for required_macro in [
        "StageFileNew",
        "PrepareCleanOld",
        "CommitFileAtomic",
        "RollbackFileAtomic",
        "CleanupFileOld",
    ] {
        assert!(
            defined_macros.contains(required_macro),
            "missing required transactional macro '{required_macro}'"
        );
    }
    assert!(
        !defined_macros.contains("InstallFileAtomic"),
        "legacy non-transactional InstallFileAtomic macro must be removed"
    );
}

#[test]
fn nsis_script_two_phase_file_lists_and_reverse_rollback_match_exactly() {
    let script = load_nsis_script();

    let mut staged: Vec<(String, String)> = Vec::new();
    let mut prepared_old: Vec<(String, String)> = Vec::new();
    let mut committed: Vec<(String, String)> = Vec::new();
    let mut cleaned: Vec<(String, String)> = Vec::new();
    let mut rolled_back: Vec<(String, String)> = Vec::new();

    for raw_line in script.lines() {
        let line = raw_line.trim();
        if line.starts_with(';') {
            continue;
        }
        let tokens = split_quoted_args(line);
        if tokens.first().map(String::as_str) != Some("!insertmacro") {
            continue;
        }
        match tokens.get(1).map(String::as_str) {
            Some("StageFileNew") => {
                assert_eq!(tokens.len(), 5, "StageFileNew expects 3 args: {line}");
                staged.push((tokens[2].clone(), tokens[4].clone()));
            }
            Some("PrepareCleanOld") => {
                assert_eq!(tokens.len(), 4, "PrepareCleanOld expects 2 args: {line}");
                prepared_old.push((tokens[2].clone(), tokens[3].clone()));
            }
            Some("CommitFileAtomic") => {
                assert_eq!(tokens.len(), 4, "CommitFileAtomic expects 2 args: {line}");
                committed.push((tokens[2].clone(), tokens[3].clone()));
            }
            Some("CleanupFileOld") => {
                assert_eq!(tokens.len(), 4, "CleanupFileOld expects 2 args: {line}");
                cleaned.push((tokens[2].clone(), tokens[3].clone()));
            }
            Some("RollbackFileAtomic") => {
                assert_eq!(tokens.len(), 4, "RollbackFileAtomic expects 2 args: {line}");
                rolled_back.push((tokens[2].clone(), tokens[3].clone()));
            }
            _ => {}
        }
    }

    assert!(
        staged.len() >= 10,
        "expected all shipped binaries, notices, and geodata in two-phase transaction; found {}",
        staged.len()
    );
    assert_eq!(
        staged, prepared_old,
        "Pre-commit PrepareCleanOld must cover every staged file to eliminate stale .old backups"
    );
    assert_eq!(
        staged, committed,
        "Phase 1 StageFileNew and Phase 2 CommitFileAtomic file lists must match exactly"
    );
    assert_eq!(
        committed, cleaned,
        "Phase 2 CommitFileAtomic and Phase 3 CleanupFileOld file lists must match exactly"
    );
    let mut expected_rollback = committed.clone();
    expected_rollback.reverse();
    assert_eq!(
        rolled_back, expected_rollback,
        "RollbackFileAtomic must roll back every committed file in strict reverse order"
    );

    // Ensure PrepareCleanOld finishes BEFORE `$CommitPhaseStarted = "1"`, which precedes Phase 2.
    let sec_core = script
        .split("Section \"$(SEC_CORE_NAME)\" SecCore")
        .nth(1)
        .and_then(|s| s.split("SectionEnd").next())
        .expect("SecCore section");
    let last_prepare_pos = sec_core
        .rfind("!insertmacro PrepareCleanOld")
        .expect("PrepareCleanOld invocations in SecCore");
    let commit_flag_pos = sec_core
        .find("StrCpy $CommitPhaseStarted \"1\"")
        .expect("StrCpy $CommitPhaseStarted \"1\" in SecCore");
    let first_commit_pos = sec_core
        .find("!insertmacro CommitFileAtomic")
        .expect("CommitFileAtomic invocations in SecCore");
    assert!(
        last_prepare_pos < commit_flag_pos && commit_flag_pos < first_commit_pos,
        "PrepareCleanOld must complete before CommitPhaseStarted=1 and CommitFileAtomic"
    );

    // Ensure RollbackFileAtomic unconditionally cleans `.new` and gates `.old` restore on CommitPhaseStarted.
    let rollback_body = script
        .split("!macro RollbackFileAtomic")
        .nth(1)
        .and_then(|s| s.split("!macroend").next())
        .expect("RollbackFileAtomic macro body");
    let delete_new_pos = rollback_body
        .find("Delete \"${TARGET_DIR}\\${DEST_NAME}.new\"")
        .expect("RollbackFileAtomic deletes .new");
    let commit_guard_pos = rollback_body
        .find("${If} $CommitPhaseStarted == \"1\"")
        .expect("RollbackFileAtomic gates .old restore on CommitPhaseStarted");
    let restore_old_pos = rollback_body
        .find("Rename \"${TARGET_DIR}\\${DEST_NAME}.old\"")
        .expect("RollbackFileAtomic restores .old");
    assert!(
        delete_new_pos < commit_guard_pos && commit_guard_pos < restore_old_pos,
        "RollbackFileAtomic must always delete .new and only restore .old when CommitPhaseStarted==1"
    );

    // Ensure CommitFileAtomic NEVER deletes `.old` after renaming `.new` into place.
    let commit_body = script
        .split("!macro CommitFileAtomic")
        .nth(1)
        .and_then(|s| s.split("!macroend").next())
        .expect("CommitFileAtomic macro body");
    let after_swap = commit_body
        .split("Rename \"${TARGET_DIR}\\${DEST_NAME}.new\"")
        .nth(1)
        .expect("CommitFileAtomic .new rename");
    assert!(
        !after_swap.contains(".old"),
        "CommitFileAtomic must keep .old backups intact until Phase 3 CleanupFileOld"
    );
}

#[test]
fn nsis_script_upgrades_service_with_no_start_and_relaunches_previous_app_on_failure() {
    let script = load_nsis_script();

    assert!(
        script.contains(r#""$INSTDIR\${SERVICE_EXE}" --install --trusted-dir "$INSTDIR""#),
        "running service upgrade must invoke --install --trusted-dir"
    );
    assert!(
        script
            .contains(r#""$INSTDIR\${SERVICE_EXE}" --install --no-start --trusted-dir "$INSTDIR""#),
        "stopped non-disabled service upgrade must invoke --install --no-start --trusted-dir"
    );
    assert!(
        script.contains("$ServiceWasDisabled != \"1\""),
        "service upgrade must skip disabled services"
    );

    let failure_block = script
        .split("install_file_failed:")
        .nth(1)
        .and_then(|s| s.split("sec_core_done:").next())
        .expect("install_file_failed block");
    assert!(
        failure_block.contains("!insertmacro RollbackFileAtomic"),
        "install_file_failed must roll back staged/swapped files"
    );
    assert!(
        failure_block.contains(r#"sc start "${SERVICE_NAME}""#),
        "install_file_failed must restart previously running verve-service"
    );
    assert!(
        failure_block.contains("Call LaunchVerveAsUser"),
        "install_file_failed must relaunch restored previous Verve app"
    );
    let relaunch_pos = failure_block.find("Call LaunchVerveAsUser").unwrap();
    let abort_pos = failure_block.find("Abort").unwrap();
    assert!(
        relaunch_pos < abort_pos,
        "LaunchVerveAsUser must run before Abort in install_file_failed"
    );
}
