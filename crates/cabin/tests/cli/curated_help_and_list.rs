//! Behavioral coverage for the curated help and exhaustive command list.

use super::*;

fn run_ok(args: &[&str]) -> String {
    let assertion = cabin().args(args).assert().success();
    String::from_utf8(assertion.get_output().stdout.clone()).expect("stdout should be utf-8")
}

#[test]
fn help_omits_hidden_subcommands() {
    let listed = parse_help_commands_block(&run_ok(&["--help"]));
    for subcommand in hidden_subcommand_names() {
        assert!(!listed.contains(&subcommand), "help listed {subcommand}");
    }
}

#[test]
fn list_includes_every_subcommand() {
    let output = run_ok(&["--list"]);
    let listed: Vec<&str> = output
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    for subcommand in all_subcommand_names() {
        // An alias follows a comma: `build, b`.
        assert!(
            listed
                .iter()
                .any(|name| name.trim_end_matches(',') == subcommand),
            "list omitted {subcommand}"
        );
    }
    assert!(listed.contains(&"help"), "list omitted help");
    assert!(!listed.iter().any(|name| name.starts_with("...")));
}

#[test]
fn hidden_subcommands_remain_in_shell_completions() {
    let output = run_ok(&["compgen", "bash"]);
    // What the script offers for the word after `cabin`.
    let (_, cabin) = output.split_once("\n        cabin)\n").unwrap();
    let offered: Vec<&str> = cabin.split('"').nth(1).unwrap().split(' ').collect();
    for subcommand in hidden_subcommand_names() {
        assert!(
            offered.contains(&subcommand.as_str())
                && output.contains(&format!("cabin,{subcommand})")),
            "completion omitted hidden command {subcommand}"
        );
    }
}

#[test]
fn bare_cabin_and_help_print_the_same_curated_help() {
    let help = run_ok(&["--help"]);
    assert_eq!(run_ok(&[]), help);
    assert_eq!(run_ok(&["help"]), help);
}

#[test]
fn help_lists_a_command_before_the_command_list_hint() {
    let listed = parse_help_commands_block(&run_ok(&["--help"]));
    assert!(listed.iter().any(|name| name == "init"));
    assert_eq!(listed.last().map(String::as_str), Some("..."));
}

#[test]
fn dots_are_a_shortcut_for_the_command_list() {
    assert_eq!(run_ok(&["..."]), run_ok(&["--list"]));
}

#[test]
fn help_describes_its_own_subcommands() {
    assert!(run_ok(&["help", "help", "build"]).contains("cabin help build"));
}

#[test]
fn dots_do_not_take_global_flags() {
    assert_eq!(
        run_ok(&["--color", "never", "..."]),
        run_ok(&["--color", "never", "--list"])
    );
    cabin()
        .args(["...", "--color", "never"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--color"));
}
