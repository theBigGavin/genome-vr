//! 支持的项目测试命令判定，供命令白名单和 Evidence 共用。

pub(crate) fn is_project_test(program: &str, args: &[String]) -> bool {
    let Some(subcommand) = args.first().map(String::as_str) else {
        return false;
    };
    match program {
        "cargo" => subcommand == "test",
        "go" => subcommand == "test",
        "npm" => {
            subcommand == "test"
                || (subcommand == "run"
                    && args.get(1).is_some_and(|script| {
                        matches!(script.as_str(), "test" | "test:unit" | "test:integration")
                    }))
        }
        "pytest" => true,
        "python" | "python3" => {
            subcommand == "-m" && args.get(1).is_some_and(|module| module == "pytest")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn recognizes_all_supported_project_test_forms() {
        for (program, arguments) in [
            ("cargo", args(&["test", "--workspace"])),
            ("go", args(&["test", "./..."])),
            ("npm", args(&["test"])),
            ("npm", args(&["run", "test"])),
            ("pytest", args(&["-q"])),
            ("python", args(&["-m", "pytest", "-q"])),
            ("python3", args(&["-m", "pytest", "-q"])),
        ] {
            assert!(
                is_project_test(program, &arguments),
                "{program} {arguments:?}"
            );
        }
    }

    #[test]
    fn rejects_non_test_or_arbitrary_commands() {
        for (program, arguments) in [
            ("cargo", args(&["check"])),
            ("go", args(&["build", "./..."])),
            ("npm", args(&["run", "build"])),
            ("npm", args(&["run", "test:watch"])),
            ("python", args(&["-m", "http.server"])),
            ("python3", args(&["-c", "print(1)"])),
            ("python3", args(&["pipeline.py", "topic"])),
            ("sh", args(&["-c", "pytest"])),
        ] {
            assert!(
                !is_project_test(program, &arguments),
                "{program} {arguments:?}"
            );
        }
    }
}
