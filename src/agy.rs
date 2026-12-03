//! Antigravity CLI lifecycle hooks run in the harness and report into the owning Core terminal.
use crate::harness::{
    Harness, run_delete_command, session_entries, task_text, valid_uuid, write_hook_report,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

const SKILLS: &[(&str, &[u8])] = &[
    (
        ".gemini/config/skills/pendragon-delegate/SKILL.md",
        include_bytes!("pendragon_delegate.md"),
    ),
    (
        ".gemini/config/skills/pendragon-delete-subagent/SKILL.md",
        include_bytes!("pendragon_delete_subagent.md"),
    ),
];

#[cfg_attr(test, allow(dead_code))]
pub fn install_customizations() -> Result<()> {
    let Some(home) = env::var_os("HOME").map(PathBuf::from) else {
        return Ok(());
    };
    install_hook_at(&home.join(".gemini/config/hooks.json"))?;
    for (rel_path, contents) in SKILLS {
        install_skill_at(&home.join(rel_path), contents)?;
    }
    Ok(())
}

pub fn install_skill_at(path: &Path, contents: &[u8]) -> Result<()> {
    if fs::read(path).is_ok_and(|installed| installed == contents) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("md.{}.tmp", std::process::id()));
    fs::write(&temporary, contents)?;
    fs::rename(temporary, path)?;
    Ok(())
}

pub fn install_hook_at(path: &Path) -> Result<()> {
    let command =
        "test -z \"$PENDRAGON_AGY_HOOK\" && echo '{}' || \"$PENDRAGON_AGY_HOOK\" --agy-hook";
    let handler = json!([{ "type": "command", "command": command, "timeout": 3 }]);
    let spec = json!({
        "SessionStart": handler,
        "PreInvocation": handler,
        "Stop": handler,
    });
    let mut root = match fs::read(path) {
        Ok(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => serde_json::Map::new(),
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes)
                .with_context(|| format!("Invalid JSON in {}", path.display()))?;
            value
                .as_object()
                .cloned()
                .with_context(|| format!("Expected JSON object in {}", path.display()))?
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(error) => return Err(error.into()),
    };
    if root.get("pendragon") == Some(&spec) {
        return Ok(());
    }
    root.insert("pendragon".into(), spec);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let mut body = serde_json::to_vec_pretty(&Value::Object(root))?;
    body.push(b'\n');
    fs::write(&temporary, body)?;
    fs::rename(temporary, path)?;
    Ok(())
}

pub fn hook() -> Result<()> {
    let mut input = String::new();
    io::stdin().lock().read_to_string(&mut input)?;
    if !input.trim().is_empty()
        && env::var_os("PENDRAGON_AGY_REPORT").is_some()
        && let Ok(event) = serde_json::from_str::<Value>(&input)
        && let Some((id, path, is_session_start)) = hook_report_fields(
            &event,
            env::var("ANTIGRAVITY_CONVERSATION_ID").ok().as_deref(),
        )
    {
        write_hook_report(
            "PENDRAGON_AGY_REPORT",
            "PENDRAGON_AGY_PID",
            Harness::Agy,
            id,
            path,
            is_session_start,
        )?;
    }
    println!("{{}}");
    Ok(())
}

fn event_str<'a>(event: &'a Value, key: &str) -> Option<&'a str> {
    event[key]
        .as_str()
        .or_else(|| event["common"][key].as_str())
}

fn hook_report_fields<'a>(
    event: &'a Value,
    env_conversation_id: Option<&str>,
) -> Option<(&'a str, &'a str, bool)> {
    let id = event_str(event, "conversationId").filter(|id| valid_uuid(id))?;
    let is_subagent = event_str(event, "parentConversationId")
        .is_some_and(|parent| !parent.is_empty())
        || env_conversation_id.is_some_and(|conv| !conv.is_empty() && conv != id);
    if is_subagent {
        return None;
    }
    let event_name = event_str(event, "hookEventName").unwrap_or_default();
    let path = event_str(event, "transcriptPath").unwrap_or_default();
    Some((id, path, event_name == "SessionStart"))
}

pub fn delete(id: &str, root: &Path) -> Result<()> {
    run_delete_command("agy", &["conversations", "clean", "--yes", id], id, root)
}

pub fn verify_transcript(_path: &Path, _id: &str, file: fs::File) -> Result<bool> {
    let mut first = String::new();
    BufReader::new(file).read_line(&mut first)?;
    if first.trim().is_empty() {
        return Ok(true);
    }
    let entry: Value = serde_json::from_str(&first)?;
    ensure!(
        entry["type"].is_string() || entry["step_index"].is_number(),
        "Unrecognized Agy transcript header"
    );
    Ok(true)
}

pub fn task_label(_path: &Path, head: &[u8], _id: &str) -> Option<String> {
    session_entries(head).find_map(|entry| {
        if entry["type"] != "USER_INPUT" {
            return None;
        }
        let content = entry["content"].as_str()?;
        task_text(extract_user_request(content))
    })
}

fn extract_user_request(content: &str) -> &str {
    const START: &str = "<USER_REQUEST>";
    const END: &str = "</USER_REQUEST>";
    if let Some(rest) = content.split_once(START).map(|(_, after)| after)
        && let Some((inner, _)) = rest.split_once(END)
    {
        return inner.trim();
    }
    content
}

pub const LAUNCH: &str = r#"
    PENDRAGON_AGY_PID=$$
    export PENDRAGON_AGY_PID
    unset ANTIGRAVITY_CONVERSATION_ID ANTIGRAVITY_PROJECT_ID
    exec agy "$@"
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extracts_user_request_for_task_label_and_verifies_transcript() -> Result<()> {
        let out = std::process::Command::new("mktemp").arg("-d").output()?;
        ensure!(out.status.success());
        let dir = Path::new(std::str::from_utf8(&out.stdout)?.trim()).to_path_buf();
        let id = "11111111-2222-4333-8444-555555555555";
        let logs = dir.join(id).join(".system_generated").join("logs");
        fs::create_dir_all(&logs)?;
        let transcript = logs.join("transcript.jsonl");
        let line = json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "content": "<USER_REQUEST>\n  Add agy support  \n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nignore\n</ADDITIONAL_METADATA>"
        });
        fs::write(&transcript, format!("{line}\n"))?;

        let session = crate::harness::Session {
            harness: Harness::Agy,
            path: transcript.to_str().unwrap().into(),
            id: id.into(),
        };
        assert!(session.verify()?);
        assert_eq!(session.task_label().as_deref(), Some("Add agy support"));

        fs::write(&transcript, "{\"unexpected\":true}\n")?;
        assert!(session.verify().is_err());

        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn install_hook_preserves_existing_hooks_and_is_idempotent() -> Result<()> {
        let out = std::process::Command::new("mktemp").arg("-d").output()?;
        ensure!(out.status.success());
        let dir = Path::new(std::str::from_utf8(&out.stdout)?.trim()).to_path_buf();
        let hooks = dir.join("config/hooks.json");

        install_hook_at(&hooks)?;
        let first = fs::read_to_string(&hooks)?;
        let parsed: Value = serde_json::from_str(&first)?;
        assert!(parsed["pendragon"]["SessionStart"].is_array());
        assert!(parsed["pendragon"]["PreInvocation"].is_array());
        assert!(parsed["pendragon"]["Stop"].is_array());

        let mut custom = parsed.as_object().unwrap().clone();
        custom.insert("other".into(), json!({ "Stop": [] }));
        fs::write(&hooks, serde_json::to_vec(&custom)?)?;
        install_hook_at(&hooks)?;
        let second: Value = serde_json::from_slice(&fs::read(&hooks)?)?;
        assert_eq!(second["other"], json!({ "Stop": [] }));
        assert_eq!(second["pendragon"], parsed["pendragon"]);

        let skill = dir.join("config/skills/pendragon-delegate/SKILL.md");
        install_skill_at(&skill, include_bytes!("pendragon_delegate.md"))?;
        let skill_text = fs::read_to_string(&skill)?;
        assert!(skill_text.contains("name: pendragon-delegate"));
        assert!(skill_text.contains("$PENDRAGON_DELEGATE"));

        let delete_skill = dir.join("config/skills/pendragon-delete-subagent/SKILL.md");
        install_skill_at(
            &delete_skill,
            include_bytes!("pendragon_delete_subagent.md"),
        )?;
        let delete_text = fs::read_to_string(&delete_skill)?;
        assert!(delete_text.contains("name: pendragon-delete-subagent"));
        assert!(delete_text.contains("--delete-subagent"));

        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn hook_report_fields_filters_subagents_and_invalid_ids() {
        let id = "11111111-2222-4333-8444-555555555555";
        let start = json!({
            "conversationId": id,
            "transcriptPath": "/tmp/transcript.jsonl",
            "hookEventName": "SessionStart",
        });
        assert_eq!(
            hook_report_fields(&start, None),
            Some((id, "/tmp/transcript.jsonl", true))
        );

        let nested = json!({
            "common": {
                "conversationId": id,
                "transcriptPath": "/tmp/transcript.jsonl",
                "hookEventName": "PreInvocation",
            }
        });
        assert_eq!(
            hook_report_fields(&nested, None),
            Some((id, "/tmp/transcript.jsonl", false))
        );

        let subagent = json!({
            "conversationId": id,
            "parentConversationId": "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
            "transcriptPath": "/tmp/transcript.jsonl",
            "hookEventName": "SessionStart",
        });
        assert_eq!(hook_report_fields(&subagent, None), None);
        assert_eq!(
            hook_report_fields(&start, Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee")),
            None
        );
        assert_eq!(
            hook_report_fields(&start, Some(id)),
            Some((id, "/tmp/transcript.jsonl", true))
        );
    }
}
