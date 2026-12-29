//! Every exec command line means what the guest's shell says it means.

use super::super::command::exec_command;
use super::LONG_LINE_READER;

/// Lines that hold one thing each that a reading of the line outside a shell can get wrong.
const LINES: &[&str] = &[
    "",
    "   ",
    "node -v",
    "/usr/local/bin/node --version",
    "./run.sh now",
    // Whitespace: a newline ends a command, a carriage return and a no-break space are part of
    // a word, and only a space and a tab separate words.
    "cp a b\nrm a",
    "rm -f a\ntouch b",
    "ls\n",
    "ls a\rb",
    "ls a\tb",
    "ls a\u{b}b\u{c}c",
    "ls a\u{a0}b\u{2028}c",
    // Words a shell acts on itself.
    "FOO=bar node -v",
    "cd /workspace",
    "echo hello",
    "if true",
    "ls ~",
    "node -v # version",
    "ll /workspace",
    "logout",
    "-x",
    "+x",
    // Syntax.
    "ls -1A '/workspace'",
    "echo $HOME",
    "rm -rf /tmp/*",
    "cat a > b",
];

#[test]
fn every_line_reaches_the_shell_as_it_was_sent() {
    for (shell_free_exec, flag) in [(true, "-c"), (false, "-lc")] {
        for line in LINES {
            let command = exec_command(line, shell_free_exec, 30_000).expect("command");
            assert_eq!(command.executable(), "/bin/sh", "{line:?}");
            assert_eq!(
                command.arguments(),
                &[flag.to_owned(), "--".to_owned(), (*line).to_owned()][..],
                "{line:?}"
            );
        }
        // The one exception: an older guest takes no argument this long.
        let line = format!("echo {}\n", "x".repeat(4_096));
        let command = exec_command(&line, shell_free_exec, 30_000).expect("command");
        assert_eq!(command.executable(), "/bin/sh");
        assert_eq!(command.arguments(), [flag, "--", LONG_LINE_READER]);
        assert_eq!(command.context().stdin(), line.as_bytes());
    }
}

/// The same property seen from what the line does, run by this host's own shell.
#[cfg(unix)]
#[test]
fn a_line_does_what_a_shell_would_do_with_it() {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::Stdio;

    let root = std::env::temp_dir().join(format!("soma-shell-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("directory");
    let root = root.canonicalize().expect("root");
    let script = root.join("script");
    std::fs::write(&script, "echo script $1\n").expect("script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("mode");
    std::fs::write(root.join("a"), "a\n").expect("file");

    let run_with = |line: &str, path: &str| {
        let command = exec_command(line, true, 30_000).expect("command");
        let stdin = command.context().stdin();
        let mut child = std::process::Command::new(command.executable())
            .args(command.arguments())
            .env_clear()
            .env("PATH", path)
            .current_dir(&root)
            .stdin(if stdin.is_empty() {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("the command starts");
        if let Some(mut pipe) = child.stdin.take() {
            pipe.write_all(stdin).expect("the line is sent");
        }
        let output = child.wait_with_output().expect("the command runs");
        (
            output.status.code(),
            String::from_utf8(output.stdout).expect("text"),
        )
    };
    let run = |line: &str| run_with(line, "/usr/bin:/bin");
    let ended = |code: i32, stdout: &str| (Some(code), stdout.to_owned());

    assert_eq!(run("cp a b\nrm a\nls"), ended(0, "b\nscript\n"));
    assert_eq!(run("rm -f b\ntouch c\nls"), ended(0, "c\nscript\n"));
    assert_eq!(run("basename x\u{a0}y"), ended(0, "x\u{a0}y\n"));
    assert_eq!(run("basename x\ry"), ended(0, "x\ry\n"));
    // A script with no `#!` line runs, and a program finds the directory it runs in.
    let named = script.to_str().expect("path");
    assert_eq!(run(&format!("{named} hi")), ended(0, "script hi\n"));
    assert_eq!(
        run("printenv PWD"),
        ended(0, &format!("{}\n", root.display()))
    );
    assert_eq!(run("/no/such/program").0, Some(127));
    assert_eq!(run("./c").0, Some(126));
    assert_eq!(run("no-such-program").0, Some(127));
    // The shell takes none of its own options from the line.
    assert_eq!(run("-x").0, Some(127));
    assert_eq!(run("+x").0, Some(127));

    // A line too long for an older guest's argument does what the short one does.
    for line in [
        "echo \"$0\"",
        "exit 7",
        "echo a\nexit 3",
        "echo a\n)",
        "cat; echo \"$?\"",
        "cat <<E\n$HOME \\\\ 'q'\nE",
        "+x",
        "set | grep -c '^__soma_line='",
    ] {
        let long = format!("{line}\n#{}", "x".repeat(4_096));
        let (long_res, short_res) = (run(&long), run(line));
        // Apple's `/bin/sh` (bash 3.2) exits 1 from `eval` on a syntax error where `-c` exits 2.
        #[cfg(target_os = "macos")]
        if line == "echo a\n)" {
            assert_eq!(long_res.1, short_res.1, "{line:?}");
            assert!(long_res.0.is_some_and(|code| code != 0), "{long_res:?}");
            assert!(short_res.0.is_some_and(|code| code != 0), "{short_res:?}");
            continue;
        }
        assert_eq!(long_res, short_res, "{line:?}");
    }
    // The newlines it ends with are part of it, and it needs nothing from the caller's `PATH`.
    let word = "x".repeat(4_096);
    assert_eq!(
        run_with(&format!("cat <<E\n{word}\n\n\n"), "/usr/bin:/bin"),
        ended(0, &format!("{word}\n\n\n"))
    );
    assert_eq!(
        run_with(&format!("echo {word}"), "/no/such/path"),
        ended(0, &format!("{word}\n"))
    );
    std::fs::remove_dir_all(&root).expect("cleaned");
}
