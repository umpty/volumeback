use std::process::Command;

fn run(arguments: &[&str]) -> (Option<i32>, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_volumeback"))
        .args(arguments)
        .output()
        .expect("volumeback runs");
    let text = |bytes| String::from_utf8(bytes).expect("text");
    (
        output.status.code(),
        text(output.stdout),
        text(output.stderr),
    )
}

#[test]
fn help_is_as_agreed() {
    insta::assert_snapshot!("program", run(&["--help"]).1);
    for command in ["list", "try", "update", "back", "clean", "close"] {
        let (code, out, _) = run(&[command, "--help"]);
        assert_eq!(code, Some(0));
        insta::assert_snapshot!(command, out);
    }
}

#[test]
fn prints_version_completions_and_manual() {
    assert_eq!(
        run(&["--version"]).1,
        format!("volumeback {}\n", env!("CARGO_PKG_VERSION"))
    );
    for shell in ["bash", "zsh", "fish"] {
        assert!(run(&["completions", shell]).1.contains("volumeback"));
    }
    assert!(run(&["man"]).1.contains(".TH volumeback"));
    assert!(run(&["man", "update"]).1.contains("allow"));
}

#[test]
fn refuses_wrong_usage() {
    for wrong in [
        &["updates"][..],
        &["update"],
        &["update", "../x"],
        &["update", "a\nb"],
        &["update", "x", "--timeout", "0"],
        &["update", "x", "--timeout", "forever"],
        &["back", "x", "--check", "true"],
        &[],
    ] {
        let (code, out, err) = run(wrong);
        assert_eq!((code, out.as_str()), (Some(2), ""), "{wrong:?}");
        assert!(
            err.contains("Usage: ") || err.contains("--help"),
            "{wrong:?}: {err}"
        );
    }
}

#[test]
fn says_when_there_is_no_docker() {
    let empty = tempfile::TempDir::new().expect("a directory");
    let run = |name: &str, value: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_volumeback"))
            .arg("list")
            .env(name, value)
            .output()
            .expect("volumeback runs");
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).expect("text")
    };
    let path = empty.path().display().to_string();
    assert!(run("PATH", &path).contains("the docker program is not on the PATH"));
}
