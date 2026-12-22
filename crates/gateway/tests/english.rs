//! With `AGENTSFLOW_LANG=en` nothing the program writes for a new user is in Russian.

use std::{path::Path, process::Command};

fn run(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_agentsflow"))
        .env("AGENTSFLOW_LANG", "en")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn assert_english(what: &str, text: &str) {
    let line = text
        .lines()
        .find(|line| line.chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c)));
    assert_eq!(line, None, "Russian text in {what}");
}

fn check_files(dir: &Path) -> usize {
    let mut count = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().is_some_and(|name| name == ".git") {
            continue;
        }
        if path.is_dir() {
            count += check_files(&path);
        } else {
            let text = std::fs::read_to_string(&path).unwrap();
            assert_english(&path.display().to_string(), &text);
            count += 1;
        }
    }
    count
}

#[test]
fn new_home_and_team_are_english() {
    let root = std::env::temp_dir().join(format!("agentsflow-english-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let home = root.join("home");
    let home_arg = home.to_str().unwrap();
    assert_english("home init", &run(&["home", "init", home_arg]));
    assert_eq!(check_files(&home), 6);
    assert_english("home check", &run(&["home", "check", home_arg]));

    let team = root.join("team.toml");
    let team_arg = team.to_str().unwrap();
    assert_english("team init", &run(&["team", "init", team_arg]));
    assert_english("team.toml", &std::fs::read_to_string(&team).unwrap());
    assert_english("team check", &run(&["team", "check", team_arg]));
    assert_english("team show", &run(&["team", "show"]));
    std::fs::remove_dir_all(root).unwrap();
}
