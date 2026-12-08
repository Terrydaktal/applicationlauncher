use serde::Deserialize;
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Deserialize)]
struct AgentRecipe {
    program: String,
    arguments: Vec<String>,
}

pub(crate) fn agent_resume_argv(
    kind: &str,
    session: &str,
    options: &[String],
) -> Option<Vec<String>> {
    static RECIPES: OnceLock<HashMap<String, AgentRecipe>> = OnceLock::new();
    let recipes = RECIPES.get_or_init(|| {
        serde_json::from_str(include_str!("agent_recipes.json"))
            .expect("valid embedded agent recipes")
    });
    let recipe = recipes.get(kind)?;
    let mut argv = vec![recipe.program.clone()];
    for argument in &recipe.arguments {
        match argument.as_str() {
            "{session}" => argv.push(session.into()),
            "{options}" => argv.extend_from_slice(options),
            _ => argv.push(argument.clone()),
        }
    }
    Some(argv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_worker_and_saved_restore_expand_the_same_agent_recipes() {
        let cases = [
            (
                "codex",
                "exact-id",
                vec!["--search".into()],
                vec!["codex", "resume", "exact-id", "--search"],
            ),
            (
                "agy",
                "exact-id",
                vec![],
                vec!["agy", "--conversation", "exact-id"],
            ),
            (
                "pi",
                "/saved/session with spaces.jsonl",
                vec!["--reuse-existing".into(), "--no-install".into()],
                vec![
                    "pi-remote-qwen-radiance",
                    "--reuse-existing",
                    "--no-install",
                    "--session",
                    "/saved/session with spaces.jsonl",
                ],
            ),
        ];
        let python = format!(
            "__name__ = 'lifecycle_worker'\n{}\nrows = json.loads(sys.argv[1]); print(json.dumps([agent_resume_argv(*row) for row in rows]))",
            super::super::WORKER,
        );
        let rows = cases
            .iter()
            .map(|(kind, id, options, _)| (kind, id, options))
            .collect::<Vec<_>>();
        let output = super::super::python_script(&python)
            .unwrap()
            .arg(serde_json::to_string(&rows).unwrap())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let live: Vec<Vec<String>> = serde_json::from_slice(&output.stdout).unwrap();
        for ((kind, id, options, expected), rendered) in cases.into_iter().zip(live) {
            assert_eq!(agent_resume_argv(kind, id, &options).unwrap(), expected);
            assert_eq!(rendered, expected);
        }
    }
}
