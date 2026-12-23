//! Binary integration tests for `mauri recover-project` and MCP `project_recover`.
//!
//! Fixtures mirror the v1 `.engine-cache/file-transaction.journal` format from
//! `tools/file-transaction.mjs`: crash before any write, mid partial apply
//! (including binary create/delete), completed-after leftover journal, external
//! divergence (journal kept, no rewrite), and a second recovery that is a no-op.

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Output, Stdio};

const JOURNAL_REL: &str = ".engine-cache/file-transaction.journal";

mod support;

mod host {
    use super::*;

    pub use super::support::Host;

    impl Host {
        pub fn project_dir(&self, name: &str) -> Result<PathBuf> {
            let dir = self.root.path().join(name);
            fs::create_dir_all(&dir)
                .with_context(|| format!("create project {}", dir.display()))?;
            Ok(dir)
        }

        pub fn run(&self, args: &[&str]) -> Result<Output> {
            self.command(args).output().context("spawn mauri")
        }

        pub fn run_json(&self, args: &[&str]) -> Result<Value> {
            let output = self.run(args)?;
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !output.status.success() {
                bail!(
                    "mauri {:?} failed ({}): stdout={stdout} stderr={stderr}",
                    args,
                    output.status
                );
            }
            parse_stdout_json(args, &stdout)
        }

        pub fn run_fail(&self, args: &[&str]) -> Result<(i32, String)> {
            let output = self.run(args)?;
            let code = output.status.code().unwrap_or(-1);
            if output.status.success() {
                bail!(
                    "mauri {:?} expected failure, got success: {}",
                    args,
                    String::from_utf8_lossy(&output.stdout)
                );
            }
            Ok((code, String::from_utf8_lossy(&output.stderr).into_owned()))
        }
    }
}

mod digest {
    use super::*;

    pub fn hex(bytes: &[u8]) -> String {
        let digest = Sha256::digest(bytes);
        let mut out = String::with_capacity(digest.len() * 2);
        for byte in digest {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }
}

mod mcp {
    use super::*;

    pub struct Session {
        child: Option<Child>,
        stdin: Option<ChildStdin>,
        stdout: BufReader<std::process::ChildStdout>,
        next_id: u64,
    }

    impl Session {
        pub fn open(host: &host::Host, project: &Path) -> Result<Self> {
            let mut child = host
                .command(&["mcp", &project.display().to_string()])
                .stdin(Stdio::piped())
                .spawn()
                .context("spawn mauri mcp")?;
            let stdin = child.stdin.take().context("mcp stdin")?;
            let stdout = BufReader::new(child.stdout.take().context("mcp stdout")?);
            let mut session = Self {
                child: Some(child),
                stdin: Some(stdin),
                stdout,
                next_id: 1,
            };
            let init = session.request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "recovery-test", "version": "0" }
                }),
            )?;
            assert_eq!(init["protocolVersion"], "2024-11-05");
            Ok(session)
        }

        fn stdin(&mut self) -> Result<&mut ChildStdin> {
            self.stdin.as_mut().context("mcp stdin closed")
        }

        pub fn request(&mut self, method: &str, params: Value) -> Result<Value> {
            let id = self.next_id;
            self.next_id += 1;
            let msg = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            });
            {
                let stdin = self.stdin()?;
                writeln!(stdin, "{}", serde_json::to_string(&msg)?).context("write mcp request")?;
                stdin.flush().context("flush mcp request")?;
            }

            let mut line = String::new();
            self.stdout.read_line(&mut line).context("read mcp reply")?;
            let reply: Value = serde_json::from_str(line.trim())
                .with_context(|| format!("parse mcp reply: {line}"))?;
            if reply.get("error").is_some() {
                bail!("mcp error for {method}: {reply}");
            }
            match reply.get("id") {
                Some(Value::Number(n)) if n.as_u64() == Some(id) => {}
                other => bail!("mcp id mismatch: expected {id}, got {other:?}"),
            }
            reply
                .get("result")
                .cloned()
                .ok_or_else(|| anyhow!("mcp reply missing result: {reply}"))
        }

        pub fn tools_list(&mut self) -> Result<Value> {
            self.request("tools/list", json!({}))
        }

        pub fn call(&mut self, name: &str, arguments: Value) -> Result<Value> {
            self.request(
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
            )
        }

        pub fn call_ok(&mut self, name: &str, arguments: Value) -> Result<Value> {
            let result = self.call(name, arguments)?;
            if result.get("isError") == Some(&Value::Bool(true)) {
                bail!("tool {name} returned isError: {result}");
            }
            parse_tool_json(&result)
        }

        pub fn call_err(&mut self, name: &str, arguments: Value) -> Result<String> {
            let result = self.call(name, arguments)?;
            if result.get("isError") != Some(&Value::Bool(true)) {
                bail!("expected isError for {name}, got {result}");
            }
            result["content"][0]["text"]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| anyhow!("error tool result missing text"))
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            self.stdin.take();
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    pub fn parse_tool_json(result: &Value) -> Result<Value> {
        let text = result["content"][0]["text"]
            .as_str()
            .ok_or_else(|| anyhow!("tool result missing text content: {result}"))?;
        serde_json::from_str(text).with_context(|| format!("tool JSON: {text}"))
    }
}

/// Build and materialize v1 file-transaction journals and matching on-disk bytes.
mod journal {
    use super::*;

    #[derive(Clone)]
    pub struct Entry {
        pub path: &'static str,
        pub before: Option<Vec<u8>>,
        pub after: Option<Vec<u8>>,
    }

    impl Entry {
        pub fn to_json(&self) -> Value {
            let before_absent = self.before.is_none();
            let after_absent = self.after.is_none();
            json!({
                "path": self.path,
                "beforeAbsent": before_absent,
                "beforeB64": self.before.as_ref().map(|b| STANDARD.encode(b)),
                "beforeHash": self.before.as_ref().map(|b| digest::hex(b)),
                "afterAbsent": after_absent,
                "afterHash": self.after.as_ref().map(|b| digest::hex(b)),
            })
        }
    }

    pub struct Doc {
        pub complete: bool,
        pub written: Vec<&'static str>,
        pub files: Vec<Entry>,
    }

    impl Doc {
        pub fn write(&self, project: &Path) -> Result<()> {
            let path = project.join(JOURNAL_REL);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("create {}", parent.display()))?;
            }
            let body = json!({
                "version": 1,
                "complete": self.complete,
                "written": self.written,
                "files": self.files.iter().map(Entry::to_json).collect::<Vec<_>>(),
            });
            fs::write(&path, serde_json::to_vec(&body)?)
                .with_context(|| format!("write journal {}", path.display()))?;
            Ok(())
        }
    }

    pub fn journal_exists(project: &Path) -> bool {
        project.join(JOURNAL_REL).is_file()
    }

    pub fn apply_disk(project: &Path, path: &str, bytes: Option<&[u8]>) -> Result<()> {
        let abs = project.join(path);
        match bytes {
            Some(data) => {
                if let Some(parent) = abs.parent() {
                    fs::create_dir_all(parent)
                        .with_context(|| format!("create {}", parent.display()))?;
                }
                fs::write(&abs, data).with_context(|| format!("write {}", abs.display()))?;
            }
            None => {
                if abs.exists() {
                    fs::remove_file(&abs).with_context(|| format!("remove {}", abs.display()))?;
                }
            }
        }
        Ok(())
    }

    pub fn read_opt(project: &Path, path: &str) -> Result<Option<Vec<u8>>> {
        let abs = project.join(path);
        if !abs.exists() {
            return Ok(None);
        }
        Ok(Some(
            fs::read(&abs).with_context(|| format!("read {}", abs.display()))?,
        ))
    }

    /// Crash after journal open, before any payload write: disk still matches before.
    pub fn install_before_crash(project: &Path) -> Result<Doc> {
        let keep_before = b"keep-before\n".to_vec();
        let keep_after = b"keep-after\n".to_vec();
        let create_after = vec![0x00, 0x01, 0xfe, 0xff];
        let gone_before = vec![0xaa, 0xbb, 0xcc];

        apply_disk(project, "keep.bin", Some(&keep_before))?;
        apply_disk(project, "create.bin", None)?;
        apply_disk(project, "gone.bin", Some(&gone_before))?;

        let doc = Doc {
            complete: false,
            written: vec![],
            files: vec![
                Entry {
                    path: "keep.bin",
                    before: Some(keep_before),
                    after: Some(keep_after),
                },
                Entry {
                    path: "create.bin",
                    before: None,
                    after: Some(create_after),
                },
                Entry {
                    path: "gone.bin",
                    before: Some(gone_before),
                    after: None,
                },
            ],
        };
        doc.write(project)?;
        Ok(doc)
    }

    /// Crash mid-commit: create + delete already applied; keep still at before.
    pub fn install_mid_crash(project: &Path) -> Result<Doc> {
        let keep_before = b"keep-before\n".to_vec();
        let keep_after = b"keep-after\n".to_vec();
        let create_after = vec![0x00, 0x01, 0xfe, 0xff];
        let gone_before = vec![0xaa, 0xbb, 0xcc];

        apply_disk(project, "keep.bin", Some(&keep_before))?;
        apply_disk(project, "create.bin", Some(&create_after))?;
        apply_disk(project, "gone.bin", None)?;

        let doc = Doc {
            complete: false,
            written: vec!["create.bin", "gone.bin"],
            files: vec![
                Entry {
                    path: "create.bin",
                    before: None,
                    after: Some(create_after),
                },
                Entry {
                    path: "gone.bin",
                    before: Some(gone_before),
                    after: None,
                },
                Entry {
                    path: "keep.bin",
                    before: Some(keep_before),
                    after: Some(keep_after),
                },
            ],
        };
        doc.write(project)?;
        Ok(doc)
    }

    /// Crash after all writes with `complete: true` journal left behind.
    pub fn install_after_crash(project: &Path) -> Result<Doc> {
        let keep_before = b"old-text\n".to_vec();
        let keep_after = b"new-text\n".to_vec();
        let create_after = vec![0x10, 0x20, 0x30];
        let gone_before = vec![0xde, 0xad];

        apply_disk(project, "keep.bin", Some(&keep_after))?;
        apply_disk(project, "create.bin", Some(&create_after))?;
        apply_disk(project, "gone.bin", None)?;

        let doc = Doc {
            complete: true,
            written: vec!["keep.bin", "create.bin", "gone.bin"],
            files: vec![
                Entry {
                    path: "keep.bin",
                    before: Some(keep_before),
                    after: Some(keep_after),
                },
                Entry {
                    path: "create.bin",
                    before: None,
                    after: Some(create_after),
                },
                Entry {
                    path: "gone.bin",
                    before: Some(gone_before),
                    after: None,
                },
            ],
        };
        doc.write(project)?;
        Ok(doc)
    }

    /// On-disk bytes match neither before nor after hashes.
    pub fn install_divergent(project: &Path) -> Result<()> {
        let unexpected = b"external-edit\n";
        apply_disk(project, "a.txt", Some(unexpected))?;
        let doc = Doc {
            complete: false,
            written: vec!["a.txt"],
            files: vec![Entry {
                path: "a.txt",
                before: Some(b"alpha\n".to_vec()),
                after: Some(b"ALPHA\n".to_vec()),
            }],
        };
        doc.write(project)?;
        Ok(())
    }

    pub fn assert_before_disk(project: &Path) -> Result<()> {
        assert_eq!(
            read_opt(project, "keep.bin")?,
            Some(b"keep-before\n".to_vec())
        );
        assert_eq!(read_opt(project, "create.bin")?, None);
        assert_eq!(read_opt(project, "gone.bin")?, Some(vec![0xaa, 0xbb, 0xcc]));
        Ok(())
    }

    pub fn assert_after_disk(project: &Path) -> Result<()> {
        assert_eq!(read_opt(project, "keep.bin")?, Some(b"new-text\n".to_vec()));
        assert_eq!(
            read_opt(project, "create.bin")?,
            Some(vec![0x10, 0x20, 0x30])
        );
        assert_eq!(read_opt(project, "gone.bin")?, None);
        Ok(())
    }
}

fn parse_stdout_json(args: &[&str], stdout: &str) -> Result<Value> {
    let line = stdout
        .lines()
        .find(|l| !l.trim().is_empty())
        .ok_or_else(|| anyhow!("mauri {:?} produced no stdout JSON", args))?;
    serde_json::from_str(line).with_context(|| format!("parse mauri {:?} stdout: {line}", args))
}

fn assert_result_shape(result: &Value, status: &str, paths: &[&str]) {
    assert!(result.is_object(), "result must be object: {result}");
    assert_eq!(result["status"], status);
    let got = result["paths"]
        .as_array()
        .unwrap_or_else(|| panic!("paths array: {result}"));
    let got: Vec<&str> = got
        .iter()
        .map(|v| v.as_str().expect("path string"))
        .collect();
    assert_eq!(got, paths, "paths mismatch in {result}");
    assert_eq!(
        result.as_object().map(|o| o.len()),
        Some(2),
        "only status+paths: {result}"
    );
}

fn recover_args(project: &Path) -> [String; 2] {
    ["recover-project".to_string(), project.display().to_string()]
}

#[test]
fn cli_recover_before_mid_after_divergence_idempotent() {
    let host = host::Host::create().expect("host");

    // Before any payload write → aborted, journal cleared, disk unchanged.
    let before_dir = host.project_dir("before").expect("before dir");
    journal::install_before_crash(&before_dir).expect("before fixture");
    let args = recover_args(&before_dir);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let aborted = host
        .run_json(&arg_refs)
        .unwrap_or_else(|e| panic!("before recover: {e}"));
    assert_result_shape(&aborted, "aborted", &[]);
    assert!(!journal::journal_exists(&before_dir));
    journal::assert_before_disk(&before_dir).expect("before disk");

    let none_again = host
        .run_json(&arg_refs)
        .unwrap_or_else(|e| panic!("before second recover: {e}"));
    assert_result_shape(&none_again, "none", &[]);

    // Mid commit with binary create/delete → roll back written paths only.
    let mid_dir = host.project_dir("mid").expect("mid dir");
    journal::install_mid_crash(&mid_dir).expect("mid fixture");
    let mid_args = recover_args(&mid_dir);
    let mid_refs: Vec<&str> = mid_args.iter().map(String::as_str).collect();
    let rolled = host
        .run_json(&mid_refs)
        .unwrap_or_else(|e| panic!("mid recover: {e}"));
    assert_result_shape(&rolled, "rolledBack", &["create.bin", "gone.bin"]);
    assert!(!journal::journal_exists(&mid_dir));
    journal::assert_before_disk(&mid_dir).expect("mid restored");

    let mid_none = host
        .run_json(&mid_refs)
        .unwrap_or_else(|e| panic!("mid second recover: {e}"));
    assert_result_shape(&mid_none, "none", &[]);

    // After successful writes with leftover complete journal → completed.
    let after_dir = host.project_dir("after").expect("after dir");
    journal::install_after_crash(&after_dir).expect("after fixture");
    let after_args = recover_args(&after_dir);
    let after_refs: Vec<&str> = after_args.iter().map(String::as_str).collect();
    let completed = host
        .run_json(&after_refs)
        .unwrap_or_else(|e| panic!("after recover: {e}"));
    assert_result_shape(
        &completed,
        "completed",
        &["keep.bin", "create.bin", "gone.bin"],
    );
    assert!(!journal::journal_exists(&after_dir));
    journal::assert_after_disk(&after_dir).expect("after disk kept");

    let after_none = host
        .run_json(&after_refs)
        .unwrap_or_else(|e| panic!("after second recover: {e}"));
    assert_result_shape(&after_none, "none", &[]);

    // External divergence → refuse, keep journal and on-disk bytes.
    let div_dir = host.project_dir("diverge").expect("diverge dir");
    journal::install_divergent(&div_dir).expect("divergent fixture");
    let before_bytes = journal::read_opt(&div_dir, "a.txt")
        .expect("read divergent")
        .expect("a.txt present");
    let div_args = recover_args(&div_dir);
    let div_refs: Vec<&str> = div_args.iter().map(String::as_str).collect();
    let (code, stderr) = host
        .run_fail(&div_refs)
        .unwrap_or_else(|e| panic!("divergence should fail: {e}"));
    assert_ne!(code, 0);
    assert!(stderr.contains("Divergence: a.txt"), "stderr={stderr}");
    assert!(journal::journal_exists(&div_dir));
    assert_eq!(
        journal::read_opt(&div_dir, "a.txt").unwrap(),
        Some(before_bytes)
    );
}

#[test]
fn mcp_project_recover_matches_cli_and_rejects_args() {
    let host = host::Host::create().expect("host");
    let dir = host.project_dir("mcp_recover").expect("mcp dir");

    let mut session = mcp::Session::open(&host, &dir).expect("mcp open");
    let listed = session.tools_list().expect("tools/list");
    let tools = listed["tools"].as_array().expect("tools array");
    assert!(
        tools.iter().any(|t| t["name"] == "project_recover"),
        "project_recover missing from {listed}"
    );

    journal::install_mid_crash(&dir).expect("mid fixture");
    let rolled = session
        .call_ok("project_recover", json!({}))
        .expect("mcp mid recover");
    assert_result_shape(&rolled, "rolledBack", &["create.bin", "gone.bin"]);
    assert!(!journal::journal_exists(&dir));
    journal::assert_before_disk(&dir).expect("mcp mid restored");

    let noop = session
        .call_ok("project_recover", json!({}))
        .expect("mcp idempotent");
    assert_result_shape(&noop, "none", &[]);

    journal::install_before_crash(&dir).expect("before fixture");
    let aborted = session
        .call_ok("project_recover", json!({}))
        .expect("mcp before recover");
    assert_result_shape(&aborted, "aborted", &[]);
    assert!(!journal::journal_exists(&dir));

    journal::install_after_crash(&dir).expect("after fixture");
    let completed = session
        .call_ok("project_recover", json!({}))
        .expect("mcp after recover");
    assert_result_shape(
        &completed,
        "completed",
        &["keep.bin", "create.bin", "gone.bin"],
    );
    assert!(!journal::journal_exists(&dir));
    journal::assert_after_disk(&dir).expect("mcp after disk");

    journal::install_divergent(&dir).expect("divergent fixture");
    let diverged = session
        .call_err("project_recover", json!({}))
        .expect("mcp divergence");
    assert!(diverged.contains("Divergence: a.txt"), "message={diverged}");
    assert!(journal::journal_exists(&dir));
    assert_eq!(
        journal::read_opt(&dir, "a.txt").unwrap(),
        Some(b"external-edit\n".to_vec())
    );

    let with_path = session
        .call_err("project_recover", json!({ "path": "a.txt" }))
        .expect("mcp rejects args");
    assert!(
        with_path.contains("takes no arguments"),
        "message={with_path}"
    );
}
