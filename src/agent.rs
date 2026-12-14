//! The reviewer agent: which program reviews, with which model, inside which sandbox.
//!
//! An agent is a command and two argument templates (interactive and headless), with a sandbox
//! mode. Presets cover Codex (`codex`, the default) and Claude Code (`claude`); `agents` in
//! config.json overrides a preset or defines another agent. Template elements:
//!
//! - `{command}`: the agent's executable;
//! - `{prompt}`: the reviewer's first message;
//! - `{model}`: the model; without one, the element goes, and so does the option before it
//!   (`"--model", "{model}"` disappears as a pair);
//! - `{effort}`: the reasoning effort of a golden review, alone or inside an element
//!   (`"model_reasoning_effort=\"{effort}\""`); without one, the element and the option before it
//!   go, as for `{model}`;
//! - `{args}`: the extra arguments, spliced in;
//! - `{codex_sandbox}`: Codex's permission profile arguments, spliced in (sandbox `codex`);
//! - `{thread}`, `{thread_dir}`, `{cwd}` inside any element.
//!
//! Sandbox modes:
//!
//! - `codex`: Codex's own sandbox, from a permission profile on its command line;
//! - `wrap`: rounds runs the agent inside an operating-system sandbox (bubblewrap on Linux,
//!   sandbox-exec on macOS): the disk read-only, writable only the thread directory, the
//!   project's build outputs, the caches, the temporary directories and the agent's own state;
//! - `none`: no sandbox (the doctor warns).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::store::Ctx;
use crate::util::{die, env_nonempty, toml_string};

/// The name of the Codex permission profile: the one the arguments define is the one they select.
pub const PROFILE: &str = "rounds";

pub fn presets() -> Value {
    json!({
        "codex": {
            "command": "codex",
            "interactive": ["{command}", "-a", "never", "{codex_sandbox}", "--model", "{model}", "-c", "model_reasoning_effort=\"{effort}\"", "{args}", "{prompt}"],
            "headless": ["{command}", "exec", "{codex_sandbox}", "--model", "{model}", "-c", "model_reasoning_effort=\"{effort}\"", "{args}", "{prompt}"],
            "golden_model": "gpt-6-astra",
            "sandbox": "codex",
            "writable": [],
            "herdr_kind": "codex"
        },
        "claude": {
            "command": "claude",
            "interactive": ["{command}", "--allowedTools", "Bash,Read,Grep,Glob,Write,Edit", "--model", "{model}", "--effort", "{effort}", "{args}", "{prompt}"],
            "headless": ["{command}", "-p", "--allowedTools", "Bash,Read,Grep,Glob,Write,Edit", "--model", "{model}", "--effort", "{effort}", "{args}", "{prompt}"],
            "golden_model": "fable",
            "sandbox": "wrap",
            "writable": ["~/.claude", "~/.claude.json", "~/.claude.json.backup", "~/.local/share/claude", "~/.local/state"],
            "herdr_kind": "claude"
        }
    })
}

pub struct Agent {
    pub name: String,
    pub command: String,
    interactive: Vec<String>,
    headless: Vec<String>,
    pub sandbox: String,
    writable: Vec<String>,
    pub herdr_kind: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The agent's frontier model, for golden reviews (`golden_model` in its definition).
    pub golden_model: Option<String>,
    args: Vec<String>,
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    value[key]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The name of the agent the config names (`reviewer.agent`, or ROUNDS_REVIEWER).
fn reviewer_name(ctx: &Ctx) -> String {
    env_nonempty("ROUNDS_REVIEWER")
        .or_else(|| ctx.config.string("/reviewer/agent"))
        .unwrap_or_else(|| "codex".into())
}

/// The agent the config names, its preset under the config's `agents` entry of the same name.
pub fn reviewer(ctx: &Ctx) -> Agent {
    agent(ctx, &reviewer_name(ctx))
}

pub const EFFORTS: [&str; 3] = ["high", "xhigh", "max"];

/// A golden review: the agent, the frontier model and the effort a thread fixed when it asked
/// for one.
pub struct Golden {
    pub agent: String,
    pub model: String,
    pub effort: String,
}

/// The golden reviewer for a new golden review: `golden.agent` in the config (else the
/// reviewer agent), `golden.model` (else the agent's frontier model), and the effort given
/// (else `golden.effort`, else xhigh). Max effort only when asked for.
pub fn golden(ctx: &Ctx, effort: Option<&str>) -> Golden {
    let name = ctx
        .config
        .string("/golden/agent")
        .unwrap_or_else(|| reviewer_name(ctx));
    let base = agent(ctx, &name);
    let Some(model) = ctx.config.string("/golden/model").or(base.golden_model) else {
        die(format!(
            "review: no frontier model for agent {name}: set `golden.model` in .review/config.json"
        ));
    };
    let effort = effort
        .map(str::to_string)
        .or_else(|| ctx.config.string("/golden/effort"))
        .unwrap_or_else(|| EFFORTS[1].to_string());
    if !EFFORTS.contains(&effort.as_str()) {
        die(format!(
            "review: unknown effort {effort:?} for a golden review; use {}",
            EFFORTS.join(", ")
        ));
    }
    Golden {
        agent: name,
        model,
        effort,
    }
}

/// The doctor's line on golden reviews: the agent, model and effort a `--golden` would get.
pub fn golden_preview(ctx: &Ctx) -> Result<String, String> {
    let name = ctx
        .config
        .string("/golden/agent")
        .unwrap_or_else(|| reviewer_name(ctx));
    if name != reviewer_name(ctx) && presets().get(&name).is_none() {
        let defined = ctx.config.value(&format!("/agents/{name}")).is_some();
        if !defined {
            return Err(format!("golden: unknown agent {name}"));
        }
    }
    let base = agent(ctx, &name);
    let model = ctx
        .config
        .string("/golden/model")
        .or(base.golden_model)
        .ok_or_else(|| format!("golden: no frontier model for agent {name}: set `golden.model`"))?;
    if !crate::util::command_exists(&base.command) {
        return Err(format!(
            "golden: {name} is not installed (the command {})",
            base.command
        ));
    }
    let effort = ctx
        .config
        .string("/golden/effort")
        .unwrap_or_else(|| EFFORTS[1].to_string());
    if !EFFORTS.contains(&effort.as_str()) {
        return Err(format!(
            "golden: unknown effort {effort:?}; use {}",
            EFFORTS.join(", ")
        ));
    }
    Ok(format!(
        "golden: {name} with {model} at {effort} effort (`review start <thread> --golden`)"
    ))
}

/// The reviewer agent for a thread: the golden one while the thread asks for a golden review,
/// else the configured one.
pub fn for_thread(ctx: &Ctx, state: &crate::store::State) -> Agent {
    let Some(golden) = state.get("golden").filter(|g| g.is_object()) else {
        return reviewer(ctx);
    };
    let field = |key: &str| golden[key].as_str().map(str::to_string);
    let mut agent = agent(ctx, &field("agent").unwrap_or_else(|| reviewer_name(ctx)));
    agent.model = field("model").or(agent.model);
    agent.effort = field("effort");
    agent
}

fn agent(ctx: &Ctx, name: &str) -> Agent {
    let name = name.to_string();
    let configured = name == reviewer_name(ctx);
    let mut def = presets().get(&name).cloned().unwrap_or_else(|| json!({}));
    if let Some(Value::Object(own)) = ctx.config.value(&format!("/agents/{name}")) {
        for (key, value) in own {
            def[key.as_str()] = value.clone();
        }
    }
    if def.get("command").is_none() || def.get("interactive").is_none() {
        die(format!(
            "review: unknown reviewer agent {name}: use codex or claude, or define it under `agents` in .review/config.json"
        ));
    }
    // The reviewer's own settings (command, model, args) belong to the configured agent; another
    // golden agent runs with its definition only.
    let own = |key: &str| {
        configured
            .then(|| {
                env_nonempty(&format!("ROUNDS_REVIEWER_{}", key.to_uppercase()))
                    .or_else(|| ctx.config.string(&format!("/reviewer/{key}")))
            })
            .flatten()
    };
    let command =
        own("command").unwrap_or_else(|| def["command"].as_str().unwrap_or_default().to_string());
    let mut args = Vec::new();
    if configured {
        args = ctx.config.strings("/reviewer/args");
        if let Some(extra) = env_nonempty("ROUNDS_REVIEWER_ARGS") {
            args.extend(shlex::split(&extra).unwrap_or_default());
        }
    }
    let interactive = strings(&def, "interactive");
    let headless = match strings(&def, "headless") {
        h if h.is_empty() => interactive.clone(),
        h => h,
    };
    Agent {
        name,
        command,
        interactive,
        headless,
        sandbox: def["sandbox"].as_str().unwrap_or("wrap").to_string(),
        writable: strings(&def, "writable"),
        herdr_kind: def["herdr_kind"].as_str().map(str::to_string),
        model: own("model"),
        effort: None,
        golden_model: def["golden_model"].as_str().map(str::to_string),
        args,
    }
}

/// Codex's permission profile, passed on its command line (nothing changes in
/// ~/.codex/config.toml): the disk readable, the project read-only, writable only the thread
/// directory, the build outputs and caches the config lists, and the temporary directories.
pub fn permission_profile(ctx: &Ctx, label: &str, thread_dir: &Path) -> String {
    let mut entries = vec![
        r#"":root" = "read""#.to_string(),
        r#"":tmpdir" = "write""#.to_string(),
        r#"":slash_tmp" = "write""#.to_string(),
    ];
    let outside = std::iter::once(thread_dir.to_string_lossy().to_string())
        .chain(ctx.config.strings("/sandbox/writable_outside"));
    entries.extend(outside.map(|path| format!(r#"{} = "write""#, toml_string(&path))));
    let mut inside = vec![r#""." = "read""#.to_string()];
    inside.extend(
        ctx.config
            .strings("/sandbox/writable_in_project")
            .iter()
            .map(|path| format!(r#"{} = "write""#, toml_string(path))),
    );
    entries.push(format!(
        r#"":workspace_roots" = {{ {} }}"#,
        inside.join(", ")
    ));
    format!(
        r#"{{ description = {}, filesystem = {{ {} }}, network = {{ enabled = {} }} }}"#,
        toml_string(&format!("rounds: {label}")),
        entries.join(", "),
        ctx.config.bool("/sandbox/network")
    )
}

pub fn profile_args(profile: &str) -> Vec<String> {
    vec![
        "-c".into(),
        format!("default_permissions={}", toml_string(PROFILE)),
        "-c".into(),
        format!("permissions.{PROFILE}={profile}"),
    ]
}

fn codex_sandbox_args(ctx: &Ctx, id: &str, dir: &Path) -> Vec<String> {
    let mut args = profile_args(&permission_profile(ctx, id, &ctx.thread_dir(id)));
    args.push("-c".into());
    args.push(trust_arg(dir));
    args
}

/// The folder's trust as an inline table: Codex splits a dotted `-c` key on every dot before it
/// reads TOML, so `projects."<path>".trust_level` breaks on a path with a dot (`~/.herdr/...`).
fn trust_arg(dir: &Path) -> String {
    format!(
        r#"projects={{{}={{trust_level="trusted"}}}}"#,
        toml_string(&dir.to_string_lossy())
    )
}

pub fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(rest),
        None => PathBuf::from(path),
    }
}

/// A template element without its value goes, and so does the option before it.
fn drop_option(out: &mut Vec<String>) {
    if out.last().is_some_and(|o| o.starts_with('-')) {
        out.pop();
    }
}

/// The reviewer's command line, ready for a launcher.
pub struct ReviewerCommand {
    /// The whole command line, the prompt included.
    pub argv: Vec<String>,
    /// For a manager that starts agents of a known kind (Herdr): the kind, and the arguments
    /// after the executable without the prompt. None when the agent runs wrapped.
    pub kind: Option<(String, Vec<String>)>,
}

impl Agent {
    fn expand(
        &self,
        template: &[String],
        ctx: &Ctx,
        id: &str,
        dir: &Path,
        prompt: &str,
    ) -> Vec<String> {
        let thread_dir = ctx.thread_dir(id).to_string_lossy().to_string();
        let cwd = dir.to_string_lossy().to_string();
        let mut out: Vec<String> = Vec::new();
        for element in template {
            match element.as_str() {
                "{command}" => out.push(self.command.clone()),
                "{prompt}" => out.push(prompt.to_string()),
                "{args}" => out.extend(self.args.iter().cloned()),
                "{codex_sandbox}" => out.extend(codex_sandbox_args(ctx, id, dir)),
                "{model}" => match &self.model {
                    Some(model) => out.push(model.clone()),
                    None => drop_option(&mut out),
                },
                other if other.contains("{effort}") => match &self.effort {
                    Some(effort) => out.push(other.replace("{effort}", effort)),
                    None => drop_option(&mut out),
                },
                other => out.push(
                    other
                        .replace("{thread_dir}", &thread_dir)
                        .replace("{thread}", id)
                        .replace("{cwd}", &cwd),
                ),
            }
        }
        out
    }

    pub fn command(
        &self,
        ctx: &Ctx,
        id: &str,
        dir: &Path,
        prompt: &str,
        headless: bool,
    ) -> ReviewerCommand {
        let template = if headless {
            &self.headless
        } else {
            &self.interactive
        };
        let mut inner = self.expand(template, ctx, id, dir, prompt);
        if self.sandbox == "wrap" {
            if let Some(first) = inner.first_mut() {
                *first = resolve_binary(first);
            }
            return ReviewerCommand {
                argv: self.wrap(ctx, dir, &ctx.thread_dir(id), inner),
                kind: None,
            };
        }
        let kind = self.herdr_kind.clone().map(|kind| {
            let args = inner
                .iter()
                .skip(1)
                .filter(|a| a.as_str() != prompt)
                .cloned()
                .collect();
            (kind, args)
        });
        ReviewerCommand { argv: inner, kind }
    }

    /// The paths the wrapped agent may write: the thread directory, the project's build outputs,
    /// the caches, the agent's own state, the temporary directories.
    fn writable(&self, ctx: &Ctx, dir: &Path, thread_dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut inside: Vec<PathBuf> = vec![thread_dir.to_path_buf()];
        inside.extend(
            ctx.config
                .strings("/sandbox/writable_in_project")
                .iter()
                .map(|p| dir.join(p)),
        );
        let mut outside: Vec<PathBuf> = ctx
            .config
            .strings("/sandbox/writable_outside")
            .iter()
            .chain(self.writable.iter())
            .map(|p| expand_home(p))
            .collect();
        outside.push(PathBuf::from("/tmp"));
        if let Some(tmp) = env_nonempty("TMPDIR") {
            outside.push(PathBuf::from(tmp));
        }
        (inside, outside)
    }

    /// The agent's command inside the operating system's sandbox. On Linux, bubblewrap: the disk
    /// read-only, the writable paths outside the project, the project read-only again (it may sit
    /// under one of them, /tmp for one), then the thread directory and the build outputs.
    pub fn wrap(
        &self,
        ctx: &Ctx,
        dir: &Path,
        thread_dir: &Path,
        inner: Vec<String>,
    ) -> Vec<String> {
        let (inside, outside) = self.writable(ctx, dir, thread_dir);
        let s = |p: &Path| p.to_string_lossy().to_string();
        if cfg!(target_os = "macos") {
            let mut profile =
                String::from("(version 1)(allow default)(deny file-write*)(allow file-write*");
            profile.push_str(r#" (literal "/dev/null") (regex #"^/dev/tty") (subpath "/dev/fd") (subpath "/private/tmp") (subpath "/private/var/folders")"#);
            for path in outside.iter().chain(inside.iter()) {
                profile.push_str(&format!(" (subpath {})", Value::String(s(path))));
            }
            profile.push(')');
            let mut argv = vec![exe_sandbox("sandbox-exec"), "-p".into(), profile];
            argv.extend(inner);
            return argv;
        }
        let mut argv = vec![
            exe_sandbox("bwrap"),
            "--ro-bind".into(),
            "/".into(),
            "/".into(),
            "--dev-bind".into(),
            "/dev".into(),
            "/dev".into(),
        ];
        for path in &outside {
            argv.extend(["--bind-try".into(), s(path), s(path)]);
        }
        argv.extend(["--ro-bind".into(), s(dir), s(dir)]);
        if ctx.root != dir {
            argv.extend(["--ro-bind".into(), s(&ctx.root), s(&ctx.root)]);
        }
        for path in &inside {
            argv.extend(["--bind-try".into(), s(path), s(path)]);
        }
        argv.extend(["--chdir".into(), s(dir), "--".into()]);
        argv.extend(inner);
        argv
    }
}

/// The real binary behind a command name, for the sandbox: a version manager's shim (mise, asdf)
/// writes its own state when it runs, which the read-only disk refuses, so the agent's own binary
/// runs instead. A name that is not on the PATH stays as it is.
pub fn resolve_binary(command: &str) -> String {
    let path = if command.contains('/') {
        PathBuf::from(command)
    } else {
        match std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|d| d.join(command))
                .find(|p| p.is_file())
        }) {
            Some(found) => found,
            None => return command.to_string(),
        }
    };
    let is_shim = path
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|d| d == "shims");
    if is_shim {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        for manager in ["mise", "asdf"] {
            if let Some(real) = crate::util::capture(manager, &["which", &name], None) {
                let real = real.trim();
                if !real.is_empty() && Path::new(real).is_file() {
                    return real.to_string();
                }
            }
        }
    }
    path.to_string_lossy().to_string()
}

/// The sandbox program: ROUNDS_SANDBOX names another one (the tests use a fake).
fn exe_sandbox(default: &str) -> String {
    env_nonempty("ROUNDS_SANDBOX").unwrap_or_else(|| default.to_string())
}

/// Codex asks once per project whether to trust its folder, before it starts working: an
/// interactive reviewer waits on that question in its tab. It keeps the answer in its
/// `config.toml` as `[projects."<path>"]` with `trust_level = "trusted"`, for the main checkout
/// (a worktree counts as its repository) or for the folder itself.
pub fn codex_trusts(ctx: &Ctx, dir: &Path) -> bool {
    let home = env_nonempty("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| expand_home("~/.codex"));
    let Ok(config) = std::fs::read_to_string(home.join("config.toml")) else {
        return false;
    };
    let mut paths = Vec::new();
    for path in [ctx.root.as_path(), dir] {
        paths.push(path.to_path_buf());
        if let Ok(real) = path.canonicalize() {
            paths.push(real);
        }
    }
    let headers: Vec<String> = paths
        .iter()
        .flat_map(|p| {
            let p = p.to_string_lossy();
            [format!("[projects.\"{p}\"]"), format!("[projects.'{p}']")]
        })
        .collect();
    let mut inside = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = headers.iter().any(|h| h == line);
        } else if inside
            && line.starts_with("trust_level")
            && line.split('=').nth(1).map(str::trim) == Some("\"trusted\"")
        {
            return true;
        }
    }
    false
}

/// The note `review start` and `review doctor` print when the Codex reviewer will ask to trust
/// the project.
pub fn trust_note(ctx: &Ctx) -> String {
    format!(
        "Codex has not trusted {} yet: the first Codex reviewer asks once whether to trust the folder. Answer it in the reviewer's tab, or the review waits there",
        ctx.root.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_selected_profile_is_the_defined_profile() {
        let args = profile_args("{ }");
        let selected = args[1].strip_prefix("default_permissions=").unwrap();
        let selected: String = serde_json::from_str(selected).unwrap();
        let defined = args[3]
            .strip_prefix("permissions.")
            .unwrap()
            .split('=')
            .next()
            .unwrap();
        assert_eq!(selected, defined);
        assert_eq!(defined, PROFILE);
    }

    #[test]
    fn the_trust_key_has_no_dot_outside_the_path() {
        let arg = trust_arg(Path::new("/home/me/.herdr/worktrees/app/feature.x"));
        let (key, value) = arg.split_once('=').unwrap();
        assert_eq!(key, "projects");
        assert_eq!(
            value,
            r#"{"/home/me/.herdr/worktrees/app/feature.x"={trust_level="trusted"}}"#
        );
    }

    #[test]
    fn a_command_resolves_to_its_path_and_an_unknown_one_stays() {
        assert_eq!(
            resolve_binary("no-such-command-anywhere"),
            "no-such-command-anywhere"
        );
        let sh = resolve_binary("sh");
        assert!(sh.starts_with('/') && sh.ends_with("/sh"), "{sh}");
    }

    #[test]
    fn every_preset_has_a_command_templates_and_a_known_sandbox() {
        for (name, preset) in presets().as_object().unwrap() {
            assert!(preset["command"].is_string(), "{name}");
            for key in ["interactive", "headless"] {
                let template = strings(preset, key);
                assert_eq!(
                    template.first().map(String::as_str),
                    Some("{command}"),
                    "{name} {key}"
                );
                assert!(template.contains(&"{prompt}".to_string()), "{name} {key}");
            }
            assert!(
                ["codex", "wrap", "none"].contains(&preset["sandbox"].as_str().unwrap()),
                "{name}"
            );
        }
    }
}
