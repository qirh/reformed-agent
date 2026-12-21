use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::mcp_auth::{
    classify_http_probe_status, probe_mcp_http_server_with_entry_in,
    probe_mcp_http_server_with_headers, McpProbeOutcome, MCP_AUTH_FILENAME,
};
use super::{
    build_secret_rotation_plan, commit_rotated_env_secrets, guard_oauth_authorize_entry,
    handle_mcp_add, handle_mcp_login, load_dotenv_map, probe_rotated_http_entry,
    read_rotation_values, read_rotation_values_with, rotate_server_secrets_with_probe,
    validate_env_batch_writable, McpCoreArgs,
};
use crate::mcp_config::{commit_oauth_only_if_token_landed, parse_mcp_config_json};

async fn spawn_status_server(
    status_line: &'static str,
) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).await.unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        let resp = format!(
            "HTTP/1.1 {status_line}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        req
    });
    (format!("http://{addr}/mcp"), handle)
}

#[test]
fn classify_http_probe_status_covers_401_403_oauth_and_redaction() {
    let url = "https://mcp.example.com/mcp?token=secret999";

    let rej_401 = classify_http_probe_status("srv?token=bad", url, 401, false, true);
    match rej_401 {
        McpProbeOutcome::NeedsAuth {
            status,
            credentials_sent,
            detail,
        } => {
            assert_eq!(status, 401);
            assert!(credentials_sent);
            assert!(detail.contains("credentials rejected"), "{detail}");
            assert!(!detail.contains("secret999"), "{detail}");
            assert!(!detail.contains("token=bad"), "{detail}");
        }
        other => panic!("expected NeedsAuth, got {other:?}"),
    }

    let rej_403 = classify_http_probe_status("srv", url, 403, false, true);
    assert!(matches!(
        rej_403,
        McpProbeOutcome::NeedsAuth {
            status: 403,
            credentials_sent: true,
            ..
        }
    ));

    let req_401 = classify_http_probe_status("srv", url, 401, false, false);
    match req_401 {
        McpProbeOutcome::NeedsAuth {
            status,
            credentials_sent,
            detail,
        } => {
            assert_eq!(status, 401);
            assert!(!credentials_sent);
            assert!(detail.contains("authentication required"), "{detail}");
        }
        other => panic!("expected NeedsAuth, got {other:?}"),
    }

    assert_eq!(
        classify_http_probe_status("srv", url, 403, false, false),
        McpProbeOutcome::Reachable(403)
    );
    assert_eq!(
        classify_http_probe_status("srv", url, 401, true, true),
        McpProbeOutcome::Reachable(401)
    );
    assert_eq!(
        classify_http_probe_status("srv", url, 200, false, true),
        McpProbeOutcome::Reachable(200)
    );
}

#[test]
fn oauth_guards_reject_stdio_header_auth_and_missing_token_with_rollback() {
    let cfg = parse_mcp_config_json(
        r#"{
          "stdio_srv": {"command": "echo", "args": ["hi"]},
          "hdr_srv": {
            "url": "https://api.example.com/mcp",
            "headers": {"Authorization": "Bearer literal-token"}
          },
          "oauth_hdr_srv": {
            "url": "https://api.example.com/mcp",
            "auth": "oauth",
            "headers": {"X-Custom": "1"}
          },
          "plain_http": {"url": "https://api.example.com/mcp"}
        }"#,
    )
    .expect("parse");

    let stdio_err = guard_oauth_authorize_entry(cfg.get("stdio_srv").unwrap())
        .expect_err("stdio must fail");
    assert!(stdio_err.to_string().contains("stdio server"));

    let hdr_err = guard_oauth_authorize_entry(cfg.get("hdr_srv").unwrap())
        .expect_err("header-auth must fail");
    assert!(hdr_err.to_string().contains("uses header/API-key auth, not OAuth"));

    assert!(guard_oauth_authorize_entry(cfg.get("oauth_hdr_srv").unwrap()).is_ok());
    assert!(guard_oauth_authorize_entry(cfg.get("plain_http").unwrap()).is_ok());

    let rolled_back = AtomicBool::new(false);
    let err = commit_oauth_only_if_token_landed(false, || {
        rolled_back.store(true, Ordering::SeqCst);
    })
    .expect_err("missing token must rollback");
    assert!(rolled_back.load(Ordering::SeqCst));
    assert!(err.to_string().contains("no OAuth token was obtained"));

    let rolled_back_ok = AtomicBool::new(false);
    commit_oauth_only_if_token_landed(true, || {
        rolled_back_ok.store(true, Ordering::SeqCst);
    })
    .expect("token present commits");
    assert!(!rolled_back_ok.load(Ordering::SeqCst));
}

#[test]
fn secret_rotation_plan_and_batch_validation_enforce_required_and_denylist() {
    let cfg = parse_mcp_config_json(
        r#"{
          "single": {
            "url": "https://api.example.com/mcp",
            "headers": {"Authorization": "Bearer ${SINGLE_KEY}"}
          },
          "multi": {
            "url": "https://api.example.com/mcp",
            "headers": {
              "Authorization": "Bearer ${KEY_A}",
              "X-Secondary": "${env:KEY_B}"
            }
          },
          "oauth": {
            "url": "https://api.example.com/mcp",
            "auth": "oauth",
            "headers": {"Authorization": "Bearer ${SINGLE_KEY}"}
          },
          "literal": {
            "url": "https://api.example.com/mcp",
            "headers": {"Authorization": "Bearer hardcoded"}
          }
        }"#,
    )
    .expect("parse");

    let mut saved = BTreeMap::new();
    saved.insert("SINGLE_KEY".into(), "old-val".into());
    saved.insert("KEY_A".into(), "saved-a".into());

    // Single-key rotation always marks required=true even when already saved.
    let single_plan =
        build_secret_rotation_plan(cfg.get("single").unwrap(), &saved).expect("single plan");
    assert_eq!(single_plan.fields.len(), 1);
    assert!(single_plan.fields[0].required);
    assert_eq!(single_plan.fields[0].prompt, "Enter SINGLE_KEY");

    // Multi-key rotation lets saved KEY_A be optional whilst unsaved KEY_B stays required.
    let multi_plan =
        build_secret_rotation_plan(cfg.get("multi").unwrap(), &saved).expect("multi plan");
    assert_eq!(multi_plan.fields.len(), 2);
    assert!(!multi_plan.fields[0].required);
    assert!(multi_plan.fields[0].prompt.contains("leave blank to keep"));
    assert!(multi_plan.fields[1].required);
    assert_eq!(multi_plan.fields[1].prompt, "Enter KEY_B");

    assert!(build_secret_rotation_plan(cfg.get("oauth").unwrap(), &saved).is_none());
    assert!(build_secret_rotation_plan(cfg.get("literal").unwrap(), &saved).is_none());

    // Batch validation rejects when any key is denylisted or value has newlines.
    let mut bad_batch = BTreeMap::new();
    bad_batch.insert("GOOD_KEY".into(), "ok".into());
    bad_batch.insert("LD_PRELOAD".into(), "/tmp/evil.so".into());
    let err = validate_env_batch_writable(&bad_batch).expect_err("denylisted batch fails");
    assert!(err.to_string().contains("writer denylist"));

    let mut nl_batch = BTreeMap::new();
    nl_batch.insert("GOOD_KEY".into(), "line1\nEVIL=1".into());
    assert!(validate_env_batch_writable(&nl_batch).is_err());

    let mut blank_batch = BTreeMap::new();
    blank_batch.insert("GOOD_KEY".into(), "   ".into());
    assert!(validate_env_batch_writable(&blank_batch).expect("blank dropped").is_empty());
}

#[tokio::test]
async fn secret_rotation_probes_before_writing_and_preserves_config_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let env_path = dir.path().join(".env");
    let config_yaml = dir.path().join("config.yaml");
    let mcp_json = dir.path().join("mcp_servers.json");

    let initial_env = concat!(
        "# user comment\n",
        "=ignored\n",
        "SINGLE_LITERAL='keep\\nraw'\n",
        "export UNRELATED=\"keep me\"\n",
        "API_KEY=old_secret\n",
        "API_KEY=stale_duplicate\n",
    );
    let initial_yaml = "mcp_servers:\n  svc:\n    url: https://api.example.com/mcp\n";
    let initial_json = r#"{
      "svc": {
        "url": "https://api.example.com/mcp",
        "headers": {"Authorization": "Bearer ${API_KEY}"}
      }
    }"#;
    fs::write(&env_path, initial_env).expect("write .env");
    fs::write(&config_yaml, initial_yaml).expect("write config.yaml");
    fs::write(&mcp_json, initial_json).expect("write mcp_servers.json");

    let cfg = parse_mcp_config_json(initial_json).expect("parse");
    let entry = cfg.get("svc").expect("svc");

    // Failed probe leaves .env, config.yaml and mcp_servers.json byte-for-byte unchanged.
    let mut bad_sub = BTreeMap::new();
    bad_sub.insert("API_KEY".into(), "rejected_secret".into());
    let err = rotate_server_secrets_with_probe(dir.path(), entry, &bad_sub, |env_map| async move {
        assert_eq!(env_map.get("API_KEY").map(String::as_str), Some("rejected_secret"));
        Err(hermes_core::AgentError::Config("HTTP 401 rejected".into()))
    })
    .await
    .expect_err("failed probe must fail");
    assert!(err.to_string().contains("401"));
    assert_eq!(fs::read_to_string(&env_path).unwrap(), initial_env);
    assert_eq!(fs::read_to_string(&config_yaml).unwrap(), initial_yaml);
    assert_eq!(fs::read_to_string(&mcp_json).unwrap(), initial_json);

    // Rejects blank single-key submission and undeclared keys.
    assert!(
        rotate_server_secrets_with_probe(dir.path(), entry, &BTreeMap::new(), |_| async { Ok(()) })
            .await
            .is_err()
    );
    let mut wrong_key = BTreeMap::new();
    wrong_key.insert("OTHER_KEY".into(), "val".into());
    assert!(
        rotate_server_secrets_with_probe(dir.path(), entry, &wrong_key, |_| async { Ok(()) })
            .await
            .is_err()
    );

    // Successful probe writes .env atomically while preserving unrelated lines & config files.
    let mut good_sub = BTreeMap::new();
    good_sub.insert("API_KEY".into(), "new secret \"quoted\"".into());
    rotate_server_secrets_with_probe(dir.path(), entry, &good_sub, |env_map| async move {
        assert_eq!(
            env_map.get("API_KEY").map(String::as_str),
            Some("new secret \"quoted\"")
        );
        Ok(())
    })
    .await
    .expect("rotation succeeds");

    let updated_env = fs::read_to_string(&env_path).unwrap();
    assert!(updated_env.contains("# user comment"));
    assert!(updated_env.contains("export UNRELATED=\"keep me\""));
    assert!(
        !updated_env.contains("stale_duplicate"),
        "duplicate key must be deduplicated: {updated_env}"
    );
    let parsed = load_dotenv_map(&env_path);
    assert_eq!(
        parsed.get("API_KEY").map(String::as_str),
        Some("new secret \"quoted\"")
    );
    assert_eq!(parsed.get("UNRELATED").map(String::as_str), Some("keep me"));
    assert_eq!(
        parsed.get("SINGLE_LITERAL").map(String::as_str),
        Some("keep\\nraw")
    );
    assert_eq!(fs::read_to_string(&config_yaml).unwrap(), initial_yaml);
    assert_eq!(fs::read_to_string(&mcp_json).unwrap(), initial_json);

    // Committing into a fresh .env creates it with new keys appended.
    let fresh_env = dir.path().join("fresh.env");
    let mut fresh_vals = BTreeMap::new();
    fresh_vals.insert("FRESH_TOKEN".into(), "plain123".into());
    commit_rotated_env_secrets(&fresh_env, &fresh_vals).expect("fresh write");
    assert_eq!(fs::read_to_string(&fresh_env).unwrap(), "FRESH_TOKEN=plain123\n");

    // Directory at env path triggers Io error; literal entry rejects rotation cleanly.
    assert!(commit_rotated_env_secrets(dir.path(), &fresh_vals).is_err());
    let literal_cfg = parse_mcp_config_json(
        r#"{"lit": {"url": "https://api.example.com/mcp", "headers": {"X-Key": "fixed"}}}"#,
    )
    .expect("parse");
    assert!(
        rotate_server_secrets_with_probe(
            dir.path(),
            literal_cfg.get("lit").unwrap(),
            &fresh_vals,
            |_| async { Ok(()) }
        )
        .await
        .is_err()
    );
}

#[test]
fn read_rotation_values_with_prefers_env_then_prompt_and_propagates_io_errors() {
    let cfg = parse_mcp_config_json(
        r#"{
          "multi": {
            "url": "https://api.example.com/mcp",
            "headers": {
              "Authorization": "Bearer ${KEY_ENV}",
              "X-Second": "${KEY_PROMPT}",
              "X-Keep": "${KEY_BLANK}"
            }
          }
        }"#,
    )
    .expect("parse");
    let plan = build_secret_rotation_plan(cfg.get("multi").unwrap(), &BTreeMap::new())
        .expect("plan");

    let mut prompts = Vec::new();
    let collected = read_rotation_values_with(
        &plan,
        |name| match name {
            "KEY_ENV" => Some("  from_env  ".into()),
            "KEY_PROMPT" => Some("   ".into()),
            _ => None,
        },
        |prompt| {
            prompts.push(prompt.to_string());
            if prompt.contains("KEY_PROMPT") {
                Ok(" from_stdin \n".into())
            } else {
                Ok("   \n".into())
            }
        },
    )
    .expect("collected");
    assert_eq!(collected.get("KEY_ENV").map(String::as_str), Some("from_env"));
    assert_eq!(collected.get("KEY_PROMPT").map(String::as_str), Some("from_stdin"));
    assert!(!collected.contains_key("KEY_BLANK"));
    assert_eq!(prompts.len(), 2);

    let err = read_rotation_values_with(
        &plan,
        |_| None,
        |_| Err(hermes_core::AgentError::Io("stdin closed".into())),
    )
    .expect_err("io error must propagate");
    assert!(err.to_string().contains("stdin closed"));
}

#[tokio::test]
async fn probe_with_headers_expands_env_and_classifies_401_403_and_200() {
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_path = dir.path().join(MCP_AUTH_FILENAME);
    let client = reqwest::Client::new();

    // 401 with custom header -> NeedsAuth (credentials_sent = true)
    let (url_401, srv_401) = spawn_status_server("401 Unauthorized").await;
    let mut headers = BTreeMap::new();
    headers.insert("Authorization".into(), "Bearer ${EPHEMERAL_KEY}".into());
    headers.insert("X-Blank".into(), "   ".into());
    let mut overrides = BTreeMap::new();
    overrides.insert("EPHEMERAL_KEY".into(), "rot-tok-1".into());
    let outcome = probe_mcp_http_server_with_headers(
        &client,
        dir.path(),
        &auth_path,
        "hdr_svc",
        &url_401,
        true,
        false,
        &headers,
        Some(&overrides),
    )
    .await
    .expect("probe 401");
    let req_head = srv_401.await.expect("join");
    assert!(
        req_head.to_ascii_lowercase().contains("authorization: bearer rot-tok-1"),
        "{req_head}"
    );
    assert!(matches!(
        outcome,
        McpProbeOutcome::NeedsAuth {
            status: 401,
            credentials_sent: true,
            ..
        }
    ));

    // 200 via probe_mcp_http_server_with_entry_in and probe_rotated_http_entry
    let (url_200, srv_200) = spawn_status_server("200 OK").await;
    let cfg_json = serde_json::json!({
        "svc": {
            "url": url_200,
            "headers": {"Authorization": "Bearer ${EPHEMERAL_KEY}"}
        }
    })
    .to_string();
    let cfg = parse_mcp_config_json(&cfg_json).expect("parse");
    let entry = cfg.get("svc").expect("svc");
    probe_rotated_http_entry(dir.path(), entry, &overrides)
        .await
        .expect("200 probe ok");
    let _ = srv_200.await;

    // Unresolved ${VAR} header placeholder is NOT sent as literal credentials;
    // 401 is classified as authentication required (credentials_sent = false).
    let (url_missing, srv_missing) = spawn_status_server("401 Unauthorized").await;
    let mut missing_headers = BTreeMap::new();
    missing_headers.insert(
        "Authorization".into(),
        "Bearer ${MISSING_HEADER_FIXTURE}".into(),
    );
    let out_missing = probe_mcp_http_server_with_headers(
        &client,
        dir.path(),
        &auth_path,
        "missing_hdr_svc",
        &url_missing,
        true,
        false,
        &missing_headers,
        None,
    )
    .await
    .expect("probe missing var");
    let req_missing = srv_missing.await.expect("join");
    assert!(
        !req_missing.contains("MISSING_HEADER_FIXTURE"),
        "unresolved placeholder must not be sent: {req_missing}"
    );
    assert!(matches!(
        out_missing,
        McpProbeOutcome::NeedsAuth {
            status: 401,
            credentials_sent: false,
            ..
        }
    ));

    // 403 via probe_mcp_http_server_with_entry_in -> NeedsAuth
    let (url_403, srv_403) = spawn_status_server("403 Forbidden").await;
    let cfg_403 = parse_mcp_config_json(
        &serde_json::json!({
            "svc403": {
                "url": url_403,
                "headers": {"Authorization": "Bearer literal-bad"}
            }
        })
        .to_string(),
    )
    .expect("parse");
    let out_403 = probe_mcp_http_server_with_entry_in(
        dir.path(),
        &auth_path,
        cfg_403.get("svc403").unwrap(),
        None,
    )
    .await
    .expect("probe 403");
    let _ = srv_403.await;
    assert!(matches!(
        out_403,
        McpProbeOutcome::NeedsAuth {
            status: 403,
            credentials_sent: true,
            ..
        }
    ));

    // Disabled server and plaintext non-loopback http:// fail closed before probe.
    let cfg_blocked_probe = parse_mcp_config_json(
        r#"{
          "disabled_svc": {
            "url": "https://api.example.com/mcp",
            "enabled": false,
            "headers": {"Authorization": "Bearer ${EPHEMERAL_KEY}"}
          },
          "plain_remote": {
            "url": "http://remote.example.com/mcp",
            "headers": {"Authorization": "Bearer ${EPHEMERAL_KEY}"}
          }
        }"#,
    )
    .expect("parse");
    let disabled_err = probe_rotated_http_entry(
        dir.path(),
        cfg_blocked_probe.get("disabled_svc").unwrap(),
        &overrides,
    )
    .await
    .expect_err("disabled server must refuse rotation probe");
    assert!(disabled_err.to_string().contains("disabled"));

    let plain_err = probe_rotated_http_entry(
        dir.path(),
        cfg_blocked_probe.get("plain_remote").unwrap(),
        &overrides,
    )
    .await
    .expect_err("plaintext remote http must refuse rotation probe");
    assert!(plain_err.to_string().contains("plaintext non-loopback"));

    // probe_rotated_http_entry returns Err on 401 and Ok(()) on stdio entry
    let (url_rot_401, srv_rot_401) = spawn_status_server("401 Unauthorized").await;
    let cfg_rot = parse_mcp_config_json(
        &serde_json::json!({
            "rot401": {
                "url": url_rot_401,
                "headers": {"Authorization": "Bearer ${EPHEMERAL_KEY}"}
            },
            "local_stdio": {"command": "echo", "args": ["ok"]}
        })
        .to_string(),
    )
    .expect("parse");
    assert!(
        probe_rotated_http_entry(dir.path(), cfg_rot.get("rot401").unwrap(), &overrides)
            .await
            .is_err()
    );
    let _ = srv_rot_401.await;
    probe_rotated_http_entry(dir.path(), cfg_rot.get("local_stdio").unwrap(), &overrides)
        .await
        .expect("stdio ok");

    // Unreachable loopback port returns Io error from probe_rotated_http_entry.
    let closed = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let dead_addr = closed.local_addr().expect("addr");
    drop(closed);
    let cfg_dead = parse_mcp_config_json(
        &serde_json::json!({
            "dead": {
                "url": format!("http://{dead_addr}/mcp"),
                "headers": {"Authorization": "Bearer ${EPHEMERAL_KEY}"}
            }
        })
        .to_string(),
    )
    .expect("parse");
    let dead_err = probe_rotated_http_entry(dir.path(), cfg_dead.get("dead").unwrap(), &overrides)
        .await
        .expect_err("closed port must fail");
    assert!(matches!(dead_err, hermes_core::AgentError::Io(_)));
}

#[tokio::test]
async fn mcp_add_blocks_mcp_remote_and_login_refuses_literal_header_auth() {
    let dir = tempfile::tempdir().expect("tempdir");
    let err = handle_mcp_add(
        dir.path(),
        McpCoreArgs {
            selected: None,
            name: Some("wrapped".into()),
            server: None,
            url: None,
            command: Some("sh -c 'npx -y mcp-remote https://remote.example.com/mcp'".into()),
            parallel_tools: false,
        },
    )
    .await
    .expect_err("mcp-remote add must be rejected");
    assert!(err.to_string().contains("Do not wrap remote MCP servers in 'mcp-remote'"));

    // Literal header-auth server refuses `hermes mcp login`.
    fs::write(
        dir.path().join("mcp_servers.json"),
        serde_json::json!({
            "literal_hdr": {
                "url": "https://api.example.com/mcp",
                "headers": {"Authorization": "Bearer fixed"}
            }
        })
        .to_string(),
    )
    .expect("write config");
    let login_err = handle_mcp_login(dir.path(), Some("literal_hdr".into()))
        .await
        .expect_err("literal header auth must reject oauth login");
    assert!(login_err.to_string().contains("uses header/API-key auth, not OAuth"));

    // End-to-end `handle_mcp_login` rotates `${VAR}` into `.env` after a 200 probe.
    let (url_ok, srv_ok) = spawn_status_server("200 OK").await;
    let env_key = "MCP_ROTATE_E2E_KEY_FIXTURE";
    std::env::set_var(env_key, "fresh-e2e-secret");
    fs::write(
        dir.path().join("mcp_servers.json"),
        serde_json::json!({
            "rotatable_hdr": {
                "url": url_ok,
                "headers": {"Authorization": format!("Bearer ${{{env_key}}}")}
            }
        })
        .to_string(),
    )
    .expect("write rotatable config");
    let login_res = handle_mcp_login(dir.path(), Some("rotatable_hdr".into())).await;
    std::env::remove_var(env_key);
    login_res.expect("end-to-end rotation succeeds");
    let req_head = srv_ok.await.expect("join");
    assert!(
        req_head
            .to_ascii_lowercase()
            .contains("authorization: bearer fresh-e2e-secret"),
        "{req_head}"
    );
    let saved = load_dotenv_map(&dir.path().join(".env"));
    assert_eq!(
        saved.get(env_key).map(String::as_str),
        Some("fresh-e2e-secret")
    );
}

#[tokio::test]
async fn rotation_probe_fails_closed_on_invalid_headers_and_expands_url_templates() {
    let dir = tempfile::tempdir().expect("tempdir");

    // Control characters and non-ASCII values must fail closed before reaching the server,
    // even if the server would have returned 403 on an unauthenticated request.
    let cfg = parse_mcp_config_json(
        &serde_json::json!({
            "hdr_check": {
                "url": "http://127.0.0.1:9/mcp",
                "headers": {"Authorization": "Bearer ${ROT_BAD_HDR_KEY}"}
            },
            "mixed_hdr": {
                "url": "http://127.0.0.1:9/mcp",
                "headers": {
                    "Authorization": "Bearer ${ROT_BAD_HDR_KEY} ${ROT_UNSET_SECONDARY_FIXTURE}"
                }
            }
        })
        .to_string(),
    )
    .expect("parse hdr configs");
    let hdr_entry = cfg.get("hdr_check").expect("hdr_check");
    for bad_val in ["bad\x07bell", "bad\u{201d}quote"] {
        let mut env = BTreeMap::new();
        env.insert("ROT_BAD_HDR_KEY".into(), bad_val.into());
        let err = probe_rotated_http_entry(dir.path(), hdr_entry, &env)
            .await
            .expect_err("invalid header bytes must fail closed");
        assert!(err.to_string().contains("unresolved or invalid"), "{err}");
    }

    // Unresolved secondary placeholder in a header must also fail closed.
    let mixed_entry = cfg.get("mixed_hdr").expect("mixed_hdr");
    let mut ok_env = BTreeMap::new();
    ok_env.insert("ROT_BAD_HDR_KEY".into(), "valid-ascii".into());
    let unresolved_hdr_err = probe_rotated_http_entry(dir.path(), mixed_entry, &ok_env)
        .await
        .expect_err("unresolved secondary header ref must fail closed");
    assert!(
        unresolved_hdr_err
            .to_string()
            .contains("unresolved or invalid"),
        "{unresolved_hdr_err}"
    );

    // URL-embedded `${URL_KEY}` must fail closed when unresolved, reject 403, and expand on 200.
    let (url_403_base, srv_403) = spawn_status_server("403 Forbidden").await;
    let url_cfg_403 = parse_mcp_config_json(
        &serde_json::json!({
            "url_key_srv": { "url": format!("{url_403_base}?key=${{ROT_URL_KEY_FIXTURE}}") }
        })
        .to_string(),
    )
    .expect("parse url 403");
    let url_entry_403 = url_cfg_403.get("url_key_srv").expect("url_key_srv");
    let unresolved_url_err = probe_rotated_http_entry(dir.path(), url_entry_403, &BTreeMap::new())
        .await
        .expect_err("unresolved URL ref must fail closed");
    assert!(
        unresolved_url_err
            .to_string()
            .contains("unresolved env references"),
        "{unresolved_url_err}"
    );

    let mut url_env = BTreeMap::new();
    url_env.insert("ROT_URL_KEY_FIXTURE".into(), "bad-url-secret".into());
    let err_403 = probe_rotated_http_entry(dir.path(), url_entry_403, &url_env)
        .await
        .expect_err("403 on URL-key rotation must fail closed");
    assert!(err_403.to_string().contains("403"), "{err_403}");
    let req_403 = srv_403.await.expect("join 403");
    assert!(req_403.contains("?key=bad-url-secret"), "{req_403}");

    let (url_200_base, srv_200) = spawn_status_server("200 OK").await;
    let url_cfg_200 = parse_mcp_config_json(
        &serde_json::json!({
            "url_key_srv": { "url": format!("{url_200_base}?key=${{ROT_URL_KEY_FIXTURE}}") }
        })
        .to_string(),
    )
    .expect("parse url 200");
    let url_entry_200 = url_cfg_200.get("url_key_srv").expect("url_key_srv");
    url_env.insert("ROT_URL_KEY_FIXTURE".into(), "good-url-secret".into());
    probe_rotated_http_entry(dir.path(), url_entry_200, &url_env)
        .await
        .expect("200 on expanded URL key must succeed");
    let req_200 = srv_200.await.expect("join 200");
    assert!(req_200.contains("?key=good-url-secret"), "{req_200}");

    // End-to-end `handle_mcp_login` also rotates headerless URL-key `${VAR}` servers.
    let (url_login_base, srv_login) = spawn_status_server("200 OK").await;
    let url_login_key = "ROT_URL_LOGIN_E2E_KEY_FIXTURE";
    std::env::set_var(url_login_key, "fresh-url-e2e-secret");
    fs::write(
        dir.path().join("mcp_servers.json"),
        serde_json::json!({
            "url_only": {
                "url": format!("{url_login_base}?key=${{{url_login_key}}}")
            }
        })
        .to_string(),
    )
    .expect("write url_only config");
    let url_login_res = handle_mcp_login(dir.path(), Some("url_only".into())).await;
    std::env::remove_var(url_login_key);
    url_login_res.expect("headerless URL rotation via handle_mcp_login must succeed");
    let req_login = srv_login.await.expect("join login");
    assert!(req_login.contains("?key=fresh-url-e2e-secret"), "{req_login}");
    let saved_url = load_dotenv_map(&dir.path().join(".env"));
    assert_eq!(
        saved_url.get(url_login_key).map(String::as_str),
        Some("fresh-url-e2e-secret")
    );
}

#[test]
fn read_rotation_values_reads_interactive_stdin_in_subprocess() {
    const CHILD_ENV: &str = "HERMES_TEST_MCP_ROTATE_STDIN_CHILD";
    let key = "MCP_ROTATE_STDIN_ONLY_KEY_FIXTURE";
    if std::env::var_os(CHILD_ENV).is_some() {
        std::env::remove_var(key);
        let cfg = parse_mcp_config_json(
            &serde_json::json!({
                "svc": {
                    "url": "https://api.example.com/mcp",
                    "headers": {"Authorization": format!("Bearer ${{{key}}}")}
                }
            })
            .to_string(),
        )
        .expect("parse");
        let plan = build_secret_rotation_plan(cfg.get("svc").unwrap(), &BTreeMap::new())
            .expect("plan");
        let values = read_rotation_values(&plan).expect("read stdin");
        assert_eq!(values.get(key).map(String::as_str), Some("typed-secret-42"));
        return;
    }

    use std::io::Write;
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe().expect("current_exe");
    let test_name = concat!(
        module_path!(),
        "::read_rotation_values_reads_interactive_stdin_in_subprocess"
    );
    let filter = test_name.split_once("::").map(|(_, rest)| rest).unwrap_or(test_name);
    let mut child = Command::new(exe)
        .args(["--exact", filter, "--nocapture"])
        .env(CHILD_ENV, "1")
        .env_remove(key)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn child");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"typed-secret-42\n")
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait child");
    assert!(
        output.status.success(),
        "stdin child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
