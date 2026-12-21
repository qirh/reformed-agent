fn explicit_task_anchors(messages: &[Message]) -> Vec<String> {
    let Some(user) = latest_user_content(messages) else {
        return Vec::new();
    };
    let mut anchors = Vec::new();
    for raw in user.split_whitespace() {
        let token = raw
            .trim()
            .trim_matches(|ch: char| {
                matches!(
                    ch,
                    '`' | '"' | '\'' | ',' | ';' | ':' | '.' | '(' | ')' | '[' | ']' | '{' | '}'
                )
            })
            .trim_start_matches('#');
        if token.len() < 4 {
            continue;
        }
        let token_lc = token.to_ascii_lowercase();
        let explicit = token.contains('@')
            || token.starts_with('/')
            || token.starts_with("http://")
            || token.starts_with("https://")
            || token.contains(".rs")
            || token.contains(".py")
            || token.contains('_')
            || token.contains('-')
            || token.contains('/')
            || token_lc.contains("gmail")
            || token_lc.contains("google")
            || token_lc.contains("solana")
            || token_lc.contains("telegram")
            || token_lc.contains("contextlattice")
            || token_lc.contains("algotrader")
            || token_lc.contains("hermes");
        if explicit {
            anchors.push(token_lc);
        }
    }
    anchors.sort();
    anchors.dedup();
    anchors.truncate(12);
    anchors
}

// With "Use read_file on sample.txt", the only lexical anchor is the tool
// name. An answer can instead name the exact file the user asked us to read.
// Record reads at execution. Rewrites and compression can remove or repeat user messages.
fn completed_read_path(calls: &[ToolCall], result: &Message) -> Option<String> {
    if result.role != MessageRole::Tool || result.name.as_deref() != Some("read_file") {
        return None;
    }
    let id = result.tool_call_id.as_ref()?;
    let call = calls
        .iter()
        .find(|call| &call.id == id && call.function.name == "read_file")?;
    let body: Value = serde_json::from_str(result.content.as_deref()?).ok()?;
    if body.get("error").is_some() || !body["result"].is_string() {
        return None;
    }
    let args: Value = serde_json::from_str(&call.function.arguments).ok()?;
    let path = args["path"].as_str()?;
    (!path.trim().is_empty()).then(|| path.to_owned())
}

fn answer_names_requested_read(task: &[Message], reads: &[String], answer: &str) -> bool {
    let user = latest_user_content(task).unwrap_or_default();
    let names_file = |text: &str, path: &str| {
        text.match_indices(path).any(|(at, _)| {
            // Keep leading dots and internal spaces, even inside quotes or
            // asterisk emphasis. An underscore can begin or end a file name.
            let before = text[..at].trim_end_matches(['`', '\'', '"', '(', '[', '*']);
            let after = text[at + path.len()..]
                .trim_start_matches(['`', '\'', '"', ')', ']', ',', ';', ':', '.', '?', '!', '*']);
            before.chars().next_back().is_none_or(char::is_whitespace)
                && after.chars().next().is_none_or(char::is_whitespace)
        })
    };
    reads
        .iter()
        .any(|path| names_file(&user, path) && names_file(answer, path))
}

fn finalizer_task_focus_requires_retry(
    task: &[Message],
    reads: &[String],
    assistant_text: &str,
    retry_count: u32,
) -> bool {
    if retry_count >= FINALIZER_TASK_FOCUS_MAX_RETRIES {
        return false;
    }
    if assistant_text.trim().is_empty() {
        return false;
    }
    let anchors = explicit_task_anchors(task);
    if anchors.is_empty() {
        return false;
    }
    let lower = assistant_text.to_ascii_lowercase();
    if (anchors.as_slice() == ["read_file"]
        && answer_names_requested_read(task, reads, assistant_text))
        || lower.contains("blocked")
        || lower.contains("unproven")
        || lower.contains("cannot verify")
        || lower.contains("not authenticated")
    {
        return false;
    }
    anchors
        .iter()
        .take(8)
        .all(|anchor| !lower.contains(anchor.as_str()))
}

fn repo_research_retry_prompt() -> &'static str {
    "[SYSTEM] Repo research planning contract failed. Before final synthesis, produce a grounded research map.\n\
     Requirements now:\n\
     - include `REPO_RESEARCH_PLAN: complete` when covered, or `REPO_RESEARCH_PLAN: blocked` with exact blockers\n\
     - for complete research, include at least three lines shaped like `workstream=<name> status=<complete|blocked|unproven> file=<existing path> cmd=<probe>`\n\
     - include at least two distinct `file=`/`path=` evidence markers and two distinct `cmd=`/`command=` probes\n\
     - include `confidence=<high|medium|low>`\n\
     - mark uncertain claims as `status=unproven` instead of presenting them as findings."
}

fn repo_research_workstream_evidence_lines(assistant_text: &str) -> usize {
    assistant_text
        .lines()
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            lower.contains("workstream=")
                && lower.contains("status=")
                && (lower.contains("file=") || lower.contains("path="))
                && (lower.contains("cmd=") || lower.contains("command="))
        })
        .count()
}

fn repo_research_command_count(assistant_text: &str) -> usize {
    assistant_text
        .lines()
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            lower.contains("cmd=") || lower.contains("command=")
        })
        .count()
}

fn finalizer_repo_research_plan_requires_retry(
    messages: &[Message],
    assistant_text: &str,
    retry_count: u32,
) -> bool {
    if retry_count >= FINALIZER_REPO_RESEARCH_PLAN_MAX_RETRIES
        || !detect_exploratory_repo_research_intent(messages)
    {
        return false;
    }
    if assistant_text.trim().is_empty() {
        return false;
    }

    let lower = assistant_text.to_ascii_lowercase();
    let blocked_or_unproven = lower.contains("repo_research_plan: blocked")
        || lower.contains("repo_research_plan=blocked")
        || lower.contains("repo_research_plan: unproven")
        || lower.contains("repo_research_plan=unproven");
    if blocked_or_unproven {
        return !(lower.contains("blocker")
            && (lower.contains("cmd=")
                || lower.contains("command=")
                || lower.contains("file=")
                || lower.contains("path=")));
    }

    let complete = lower.contains("repo_research_plan: complete")
        || lower.contains("repo_research_plan=complete");
    let has_confidence = lower.contains("confidence=high")
        || lower.contains("confidence=medium")
        || lower.contains("confidence=low")
        || lower.contains("confidence:");
    if !complete || !has_confidence {
        return true;
    }

    if repo_research_command_count(assistant_text) < REPO_RESEARCH_MIN_COMMANDS {
        return true;
    }
    if repo_research_workstream_evidence_lines(assistant_text) < REPO_RESEARCH_MIN_WORKSTREAMS {
        return true;
    }
    if extract_explicit_evidence_paths(assistant_text).len() < REPO_RESEARCH_MIN_UNIQUE_FILES {
        return true;
    }
    assistant_references_missing_evidence_paths(assistant_text)
}
