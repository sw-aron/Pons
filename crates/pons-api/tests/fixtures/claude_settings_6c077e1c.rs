// Frozen renderer from trunk 6c077e1c, before the shared policy refactor.
// Keep this independent of tool_policy so the compatibility test detects changes
// to serialized settings, including array order, in every approval mode.
fn trunk_claude_settings(
    root: &Path,
    lanes: &Path,
    mode: ApprovalMode,
) -> Result<Value, String> {
    let mut allow: Vec<String> = ["Read", "Glob", "Grep", "LS", "TodoWrite"]
        .map(str::to_owned)
        .to_vec();
    for tool in approvals::PONS_READ_TOOLS {
        allow.push(format!("mcp__pons__{tool}"));
    }
    for tool in approvals::PONS_LANE_TOOLS {
        // Without a lane these act on the main checkout: ask.
        if !matches!(*tool, "pons_sync" | "pons_snapshot") {
            allow.push(format!("mcp__pons__{tool}"));
        }
    }
    for tool in approvals::DECISION_TOOLS {
        allow.push(format!("mcp__pons__{tool}"));
    }
    // The general chat (L112) edits in its workspace and any registered
    // repo's lanes, never a registered main checkout.
    let in_general = general::is_general(root);
    let edit_dirs = if in_general {
        general::edit_dirs(root)
    } else {
        vec![lanes.to_owned()]
    };
    for dir in &edit_dirs {
        let path = rule_path(dir)?;
        for tool in approvals::EDIT_TOOLS {
            allow.push(format!("{tool}({path})"));
        }
    }
    let mut deny: Vec<String> = approvals::CHAT_SELF_TOOLS
        .iter()
        .chain(approvals::OWNER_ONLY)
        .chain(approvals::PROMPT_TOOLS)
        .map(|t| format!("mcp__pons__{t}"))
        .collect();
    // The general chat's tools (L112): only it uses them. Its messages to
    // repo chats always reach the prompt tool, which allows watched repos
    // and asks the owner about the rest, whatever the mode.
    let mut ask = vec![approvals::QUESTION_TOOL.to_owned()];
    for tool in approvals::GENERAL_TOOLS {
        let rule = format!("mcp__pons__{tool}");
        if !in_general {
            deny.push(rule);
        } else if approvals::ASK_IN_EVERY_MODE.contains(tool) {
            ask.push(rule);
        } else {
            allow.push(rule);
        }
    }
    let checkouts = if in_general {
        general::main_checkouts()
    } else if !lanes.starts_with(root) {
        vec![root.to_owned()]
    } else {
        Vec::new()
    };
    for checkout in &checkouts {
        let path = rule_path(checkout)?;
        for tool in approvals::EDIT_TOOLS {
            deny.push(format!("{tool}({path})"));
        }
    }
    // Pons's own state (the approval mode, chats' approvals, permissions)
    // is never the chat's to edit, in any mode.
    deny.extend(approvals::pons_state_denies()?);
    Ok(json!({
        "permissions": {
            "defaultMode": mode.claude_permission_mode(),
            "allow": allow,
            "deny": deny,
            // AskUserQuestion always reaches the prompt tool, so the owner
            // answers it in the chat whatever the mode (#157).
            "ask": ask,
            "additionalDirectories": edit_dirs,
        },
        // Long Bash commands go to the background, so the chat keeps taking
        // messages while they run (#247).
        "hooks": bash_hook::settings(),
    }))
}

