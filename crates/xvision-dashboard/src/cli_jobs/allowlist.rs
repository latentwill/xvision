//! Remote CLI job policy served over `POST /api/cli/jobs`.
//!
//! The HTTP surface accepts typed argv only — no shell text, no caller-controlled
//! cwd, and no caller-controlled env. That keeps command injection out of scope,
//! but the route still needs an application-level policy so server-style or
//! live-trading commands cannot be triggered from the dashboard job API.
//!
//! ## Safe-to-surface principle
//!
//! A command is safe to surface remotely when it meets ONE of these criteria:
//!   (a) **Read-only**: it cannot mutate persistent state (e.g. `eval list`,
//!       `strategy show`, `scenario show`).
//!   (b) **Explicitly scoped + hard-limited + cancellable**: it accepts a
//!       mandatory scope argument (e.g. a strategy or scenario ID), the engine
//!       enforces hard caps on decisions/tokens/wall-clock (PR #428), and the
//!       dashboard can cancel it via `DELETE /api/cli/jobs/:id` (this track).
//!       Examples: `eval run`, `eval compare`, `eval watch`, bounded variants
//!       of `experiment run` / `model bakeoff`.
//!
//! Verbs that haven't met that bar (mutating state without a scope, spawning
//! server processes, firing live trades) stay off the allowlist regardless of
//! how convenient they would be to surface.
//!
//! This allowlist was expanded in `v2b-remote-cli-job-safety` to fold in the
//! operator-safety P1 #12 safe-eval verbs from
//! `team/intake/2026-05-20-cli-operator-safety-and-model-bakeoff.md`.
//!
//! By default the policy is an operator command allowlist: normal
//! read/eval/research commands work on live nodes with no flag, and
//! categorically dangerous heads stay denied. Setting `XVN_DASHBOARD_CLI_DEVMODE`
//! (`1`/`true`) turns the policy into a FULL bypass — every argv is accepted,
//! including live-trade and host-admin verbs. The flag is read once at startup
//! and honoured only when the dashboard binds a loopback address (see
//! [`resolve_devmode`]); on any other bind it is ignored with an error log. It
//! is an extra opt-in on top of the dashboard auth gate, never a replacement
//! for it. See [`check_argv_with_devmode`].

/// Verdict from a single allowlist check. The string is shown verbatim
/// in the dashboard's HTTP error so the operator can diagnose why a
/// job was rejected.
pub enum AllowlistDecision {
    Allow,
    Reject(String),
}

/// Single strict template. `head` is the prefix the argv must start
/// with (e.g. `["bars", "fetch"]`). `permitted_flags` lists the long
/// flags that may follow; the validator scans alternating flag/value
/// pairs after `head` and rejects anything not in this set.
struct Template {
    head: &'static [&'static str],
    permitted_flags: &'static [&'static str],
    permitted_switches: &'static [&'static str],
}

struct DeniedNested {
    head: &'static str,
    path: &'static [&'static str],
}

/// Strict templates for commands that are safe remotely only when called with
/// a constrained flag set. Each template specifies the exact subcommand prefix
/// that must appear (e.g. `["bars", "fetch"]`) and the exhaustive list of flags
/// that are permitted after that prefix.
///
/// Read-only commands (like `eval list` or `strategy show`) do not need a
/// strict template — they are covered by the SUPPORTED_SUBCOMMANDS allowlist
/// plus the DENIED_NESTED_SUBCOMMANDS denylist. Strict templates are only used
/// for commands that are safe when scoped but dangerous without constraints.
const STRICT_TEMPLATES: &[Template] = &[
    // Data fetch — safe remotely, constrained flag set.
    Template {
        head: &["bars", "fetch"],
        permitted_flags: &["--asset", "--granularity", "--from", "--to", "--source"],
        permitted_switches: &[],
    },
    // Bounded experiment run — safe when a specific experiment ID is provided
    // and the engine enforces hard caps (PR #428: --max-decisions,
    // --max-input-tokens, --max-output-tokens, --max-wall-clock).
    // The dashboard supervisor adds the runtime-cap and output-cap layer
    // on top of the engine's per-run budgets.
    Template {
        head: &["experiment", "run"],
        permitted_flags: &[
            "--id",
            "--strategy",
            "--scenario",
            "--mode",
            "--max-decisions",
            "--max-input-tokens",
            "--max-output-tokens",
            "--max-wall-clock",
            "--arm",
            "--cycles",
            "--tag",
        ],
        permitted_switches: &["--cancel-on-token-limit"],
    },
    // Bounded model bakeoff — safe when scoped to a specific strategy +
    // scenario set. Same cap story as experiment run.
    Template {
        head: &["model", "bakeoff"],
        permitted_flags: &[
            // Selection
            "--strategy",
            "--strategies",
            "--scenario",
            "--provider",
            "--models",
            // Materialization
            "--mode",
            "--clone-name-template",
            "--name",
            // Execution shape (sequential default; parallel opt-in)
            "--max-runs",
            "--run-mode",
            // Hard limits (PR #428)
            "--max-decisions",
            "--max-input-tokens",
            "--max-output-tokens",
            "--max-wall-clock",
            // Output
            // Legacy / forward-compat keys from V2B remote-cli-job-safety
            "--arm",
            "--cycles",
            "--tag",
            "--compare-with",
        ],
        permitted_switches: &[
            "--use-strategy-models",
            "--sequential",
            "--parallel",
            "--wait",
            "--cancel-on-token-limit",
            "--compare",
            "--markdown",
            "--json",
            "--yes",
        ],
    },
    // UI/agent-launched optimizer. The dashboard job supervisor makes it
    // cancellable and caps runtime/output. The cycle verb is `xvn optimize run`
    // — the SAME one operators use — so CLI runs and the dashboard converge on a
    // single path (GH #965/#968). `--max-cycles` bounds a multi-cycle run;
    // `--ipc-socket` streams live progress into the dashboard; `--mock` is an
    // optional internal smoke switch.
    Template {
        head: &["optimize", "run"],
        permitted_flags: &[
            "--session-id",
            "--config",
            "--db",
            "--strategy",
            "--budget",
            "--provider",
            "--model",
            "--objective",
            "--max-cycles",
            "--ipc-socket",
            "--mutator-provider",
            "--mutator-model",
            "--judge-provider",
            "--judge-model",
            "--day-start",
            "--day-end",
            "--baseline-start",
            "--baseline-end",
            "--experiments-per-cycle",
            "--max-output-tokens",
            "--max-consecutive-errors",
            "--max-consecutive-zero-keep",
            "--export",
        ],
        permitted_switches: &["--mock", "--json"],
    },
];

/// Top-level commands that should never be reachable through the remote CLI
/// job API, even though they may be legitimate local `xvn` commands.
const DENYLIST_SUBCOMMANDS: &[&str] = &[
    "dashboard",      // starts another HTTP server
    "mcp",            // starts an MCP server/session
    "fire-trade",     // explicit live order smoke test
    "close-position", // explicit live position mutation
    "init",           // initializes/migrates the dashboard host DB (alias: migrate)
    "live",           // guarded real-money launch — local operator only, never remote
];

/// Top-level commands that are supported through the remote CLI job API.
/// Command-specific validation can still reject a supported head below.
///
/// Safe-to-surface principle (see module doc): a verb is listed here when it
/// is read-only OR when it is explicitly scoped + hard-limited + cancellable.
const SUPPORTED_SUBCOMMANDS: &[&str] = &[
    "--help",
    "-h",
    "--version",
    "-V",
    "help",
    "agent",
    "bars",
    "doctor",
    "eod",
    "eval", // eval list, eval show, eval results, eval watch,
    // eval compare, eval cancel — all read-only or cancellable
    "example",
    "experiment", // bounded via STRICT_TEMPLATES (experiment run only)
    "indicator",
    // "migrate" is in DENYLIST_SUBCOMMANDS — intentionally absent here
    "model", // bounded model bakeoff via STRICT_TEMPLATES
    "obs",
    "optimize", // bounded via STRICT_TEMPLATES (optimize run only)
    "portfolio",
    "provider",
    "run",
    "scenario", // scenario show, scenario select — read-only paths allowed
    "show-decision",
    "store",
    "strategy", // strategy show, strategy validate — read-only paths allowed
];

/// Mutating, destructive, or host-admin paths below otherwise-supported heads.
const DENIED_NESTED_SUBCOMMANDS: &[DeniedNested] = &[
    DeniedNested {
        head: "bars",
        path: &["rm"],
    },
    DeniedNested {
        head: "bars",
        path: &["gc"],
    },
    DeniedNested {
        head: "provider",
        path: &["add"],
    },
    DeniedNested {
        head: "provider",
        path: &["remove"],
    },
    DeniedNested {
        head: "scenario",
        path: &["rm"],
    },
    DeniedNested {
        head: "scenario",
        path: &["classify"],
    },
    DeniedNested {
        head: "scenario",
        path: &["set-regime"],
    },
    // These subcommands (`strategy set-pipeline`, `strategy migrate-agents`) are
    // denied — the dashboard has no pipeline editor yet. Agent attach/detach
    // (`add-agent`, `remove-agent`) are now allowed over the trusted Tailscale
    // remote CLI.
    DeniedNested {
        head: "strategy",
        path: &["set-pipeline"],
    },
    DeniedNested {
        head: "strategy",
        path: &["migrate-agents"],
    },
    DeniedNested {
        head: "experiment",
        path: &["new"],
    },
    DeniedNested {
        head: "experiment",
        path: &["create"],
    },
    DeniedNested {
        head: "experiment",
        path: &["update"],
    },
    DeniedNested {
        head: "example",
        path: &["seed"],
    },
    DeniedNested {
        head: "obs",
        path: &["retention", "set"],
    },
    DeniedNested {
        head: "obs",
        path: &["retention", "clear"],
    },
    DeniedNested {
        head: "obs",
        path: &["janitor", "run"],
    },
    DeniedNested {
        head: "store",
        path: &["migrate"],
    },
    DeniedNested {
        head: "optimize",
        path: &["unlock"],
    },
];

/// Every real command/subcommand path the remote policy *references*
/// (allowed heads, strict-template heads, allowed draft-authoring paths,
/// and nested-denied paths), for the CLI-surface drift test. Excludes pseudo-flags
/// (--help/-h/--version/-V/help) and the defensive DENYLIST (which may name
/// commands that don't exist as xvn subcommands on purpose).
pub fn referenced_command_paths() -> Vec<Vec<&'static str>> {
    let mut paths: Vec<Vec<&'static str>> = Vec::new();
    for t in STRICT_TEMPLATES {
        paths.push(t.head.to_vec());
    }
    for s in SUPPORTED_SUBCOMMANDS {
        if s.starts_with('-') || *s == "help" {
            continue;
        }
        paths.push(vec![*s]);
    }
    // Remote-safe non-template optimize subcommands: names must exist in the
    // clap tree so the drift test passes.
    paths.push(vec!["optimize", "cancel"]);
    paths.push(vec!["optimize", "inspect"]);
    paths.push(vec!["optimize", "explain-missing-data"]);

    // Draft-authoring paths are intentionally allowed even though they mutate
    // state, so keep them visible to the clap-drift test as first-class remote
    // policy entries.
    paths.push(vec!["strategy", "create"]);
    paths.push(vec!["strategy", "new"]);
    for d in DENIED_NESTED_SUBCOMMANDS {
        let mut p = vec![d.head];
        p.extend_from_slice(d.path);
        paths.push(p);
    }
    paths
}

/// Check argv against the remote CLI policy. Empty argv is the caller's
/// concern (the route validates that separately) — this function
/// assumes at least one element.
pub fn check_argv(argv: &[String]) -> AllowlistDecision {
    if argv.is_empty() {
        return AllowlistDecision::Reject("argv is empty".into());
    }

    let head = argv[0].as_str();
    if DENYLIST_SUBCOMMANDS.contains(&head) {
        return AllowlistDecision::Reject(format!("subcommand `{head}` is not allowed over remote cli"));
    }

    if !SUPPORTED_SUBCOMMANDS.contains(&head) {
        return AllowlistDecision::Reject(format!(
            "subcommand `{head}` is not a supported remote cli subcommand"
        ));
    }

    if let Some(msg) = denied_nested_subcommand(argv) {
        return AllowlistDecision::Reject(msg);
    }

    if let Some(template) = matching_strict_template_head(argv) {
        if !argv_matches(argv, template) {
            return AllowlistDecision::Reject(format!(
                "argv for `{}` must match the supported remote cli template",
                template.head.join(" ")
            ));
        }
    } else if head == "optimize" {
        // `optimize run` is covered by a strict template above. Other subcommands
        // (ls, show, inspect, diff, export, lineage, cancel, explain-missing-data)
        // are allowed through. `unlock` is denied via DENIED_NESTED_SUBCOMMANDS
        // below. `cancel` is remote-safe because it only clears a DB lock — the
        // cycle itself runs in-process and detects the release at its next
        // candidate boundary. `inspect` is a read-only alias for `show`.
        return AllowlistDecision::Allow;
    }

    AllowlistDecision::Allow
}

/// Env var that asks for the remote CLI full-bypass dev mode.
pub const DEVMODE_ENV: &str = "XVN_DASHBOARD_CLI_DEVMODE";

/// Whether the env var asks for dev mode (`1` or, case-insensitively,
/// `true`). The request takes effect only through [`resolve_devmode`].
pub fn devmode_requested() -> bool {
    std::env::var(DEVMODE_ENV)
        .map(|v| {
            let v = v.trim();
            v == "1" || v.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

/// Decide once, at startup, whether dev mode is on for a dashboard bound to
/// `bind`.
///
/// Dev mode is honoured only on a loopback bind (`127.0.0.1`, `::1`). On any
/// other bind (including `0.0.0.0`) the request is ignored with an error log,
/// because the bypass would then be reachable from other machines. When dev
/// mode is on, a loud warning goes to the log and to stderr.
pub fn resolve_devmode(requested: bool, bind: &std::net::SocketAddr) -> bool {
    if !requested {
        return false;
    }
    if !bind.ip().is_loopback() {
        tracing::error!(
            %bind,
            "{DEVMODE_ENV} is set but IGNORED: the remote CLI bypass needs a loopback bind \
             (127.0.0.1 or ::1). Remote CLI jobs use the normal allowlist.",
        );
        return false;
    }
    tracing::warn!(
        %bind,
        "{DEVMODE_ENV} is ON: POST /api/cli/jobs accepts ANY xvn command, including live trades \
         and host-admin verbs. Use only on a trusted dev machine with no live broker credentials.",
    );
    eprintln!(
        "WARNING: {DEVMODE_ENV} is ON — POST /api/cli/jobs accepts ANY xvn command, \
         including live trades. Use only on a trusted dev machine."
    );
    true
}

/// Policy entry point for the HTTP route.
///
/// With dev mode **off** (the default) this is exactly [`check_argv`]: the
/// allowlist + denylist apply.
///
/// With dev mode **on** it is a FULL bypass — every non-empty argv is allowed,
/// including the live-trade (`fire-trade`, `close-position`) and host-admin
/// (`init`, `dashboard`, `mcp`) verbs that [`check_argv`] denies. `devmode`
/// comes from [`resolve_devmode`], so it can only be on for a loopback bind.
/// The request still has to pass the dashboard auth layers first.
pub fn check_argv_with_devmode(argv: &[String], devmode: bool) -> AllowlistDecision {
    if devmode && !argv.is_empty() {
        return AllowlistDecision::Allow;
    }
    check_argv(argv)
}

fn denied_nested_subcommand(argv: &[String]) -> Option<String> {
    let head = argv.first()?.as_str();
    for denied in DENIED_NESTED_SUBCOMMANDS {
        if denied.head == head && argv_matches_path(argv, denied.path) {
            let path = std::iter::once(head)
                .chain(denied.path.iter().copied())
                .collect::<Vec<_>>()
                .join(" ");
            return Some(format!("subcommand `{path}` is not allowed over remote cli"));
        }
    }
    None
}

fn argv_matches_path(argv: &[String], path: &[&str]) -> bool {
    if argv.len() < path.len() + 1 {
        return false;
    }
    argv.iter()
        .skip(1)
        .zip(path.iter())
        .all(|(got, want)| got.as_str() == *want)
}

fn matching_strict_template_head(argv: &[String]) -> Option<&'static Template> {
    STRICT_TEMPLATES.iter().find(|tmpl| {
        argv.len() >= tmpl.head.len()
            && argv
                .iter()
                .zip(tmpl.head.iter())
                .all(|(got, want)| got.as_str() == *want)
    })
}

fn argv_matches(argv: &[String], tmpl: &Template) -> bool {
    if argv.len() < tmpl.head.len() {
        return false;
    }
    for (got, want) in argv.iter().zip(tmpl.head.iter()) {
        if got.as_str() != *want {
            return false;
        }
    }

    // Walk the remaining args as `--flag value` pairs. Any flag
    // outside `permitted_flags` is a reject.
    let mut idx = tmpl.head.len();
    while idx < argv.len() {
        let flag = argv[idx].as_str();
        if !flag.starts_with("--") {
            return false;
        }
        if tmpl.permitted_switches.contains(&flag) {
            idx += 1;
            continue;
        }
        if !tmpl.permitted_flags.contains(&flag) {
            return false;
        }
        // Flag must have a value — refuse a trailing flag with no
        // pair so the caller can't smuggle in side-effects via
        // adjacent option parsing.
        if idx + 1 >= argv.len() {
            return false;
        }
        idx += 2;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(s: &str) -> std::net::SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn devmode_is_off_unless_requested() {
        assert!(!resolve_devmode(false, &addr("127.0.0.1:8788")));
    }

    #[test]
    fn devmode_is_honoured_on_loopback_binds() {
        assert!(resolve_devmode(true, &addr("127.0.0.1:8788")));
        assert!(resolve_devmode(true, &addr("[::1]:8788")));
    }

    #[test]
    fn devmode_is_refused_on_non_loopback_binds() {
        assert!(!resolve_devmode(true, &addr("0.0.0.0:8788")));
        assert!(!resolve_devmode(true, &addr("[::]:8788")));
        assert!(!resolve_devmode(true, &addr("100.64.0.7:8788")));
    }

    #[test]
    fn devmode_bypass_needs_the_resolved_flag() {
        let fire = argv(&["fire-trade"]);
        assert!(matches!(
            check_argv_with_devmode(&fire, false),
            AllowlistDecision::Reject(_)
        ));
        assert!(matches!(
            check_argv_with_devmode(&fire, true),
            AllowlistDecision::Allow
        ));
        assert!(matches!(
            check_argv_with_devmode(&[], true),
            AllowlistDecision::Reject(_)
        ));
    }

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    fn assert_allow(parts: &[&str]) {
        match check_argv(&argv(parts)) {
            AllowlistDecision::Allow => {}
            AllowlistDecision::Reject(msg) => panic!("expected allow, got reject: {msg}"),
        }
    }

    fn assert_reject(parts: &[&str], expected_hint: &str) {
        match check_argv(&argv(parts)) {
            AllowlistDecision::Allow => panic!("expected reject for argv {parts:?}"),
            AllowlistDecision::Reject(msg) => assert!(
                msg.contains(expected_hint),
                "reject message `{msg}` should mention `{expected_hint}`",
            ),
        }
    }

    #[test]
    fn bars_fetch_with_full_argv_is_allowed() {
        assert_allow(&[
            "bars",
            "fetch",
            "--asset",
            "BTC/USD",
            "--granularity",
            "1h",
            "--from",
            "2025-01-01",
            "--to",
            "2025-02-01",
        ]);
    }

    #[test]
    fn bars_fetch_partial_is_allowed_as_long_as_flags_are_permitted() {
        assert_allow(&["bars", "fetch", "--asset", "BTC/USD"]);
    }

    #[test]
    fn bars_fetch_with_unknown_flag_is_rejected() {
        assert_reject(
            &["bars", "fetch", "--asset", "BTC/USD", "--force", "true"],
            "supported remote cli template",
        );
    }

    #[test]
    fn bars_fetch_with_dangling_flag_is_rejected() {
        assert_reject(&["bars", "fetch", "--asset"], "supported remote cli template");
    }

    #[test]
    fn optimizer_run_mock_is_allowed() {
        assert_allow(&[
            "optimize",
            "run",
            "--session-id",
            "ui-01",
            "--mock",
            "--strategy",
            "st_1",
            "--budget",
            "5.00",
        ]);
    }

    #[test]
    fn optimizer_run_non_mock_is_allowed() {
        assert_allow(&[
            "optimize",
            "run",
            "--session-id",
            "ui-01",
            "--strategy",
            "st_1",
            "--budget",
            "5.00",
        ]);
    }

    #[test]
    fn optimizer_run_continuous_and_ipc_are_allowed() {
        // GH #965/#968: the unified verb accepts --max-cycles (multi-cycle /
        // fire-and-forget) and --ipc-socket (live dashboard streaming).
        assert_allow(&[
            "optimize",
            "run",
            "--strategy",
            "st_1",
            "--max-cycles",
            "0",
            "--ipc-socket",
            "/tmp/xvn-optimizer.sock",
        ]);
    }

    #[test]
    fn optimizer_non_run_subcommands_are_allowed_except_unlock() {
        // 1f13286d opened the allowlist: `optimize run` stays on a strict
        // template, other subcommands (cancel, inspect, explain-missing-data,
        // ls, show, …) pass through, and `unlock` alone is denied.
        assert_allow(&["optimize", "cancel", "cyc_1"]);
        assert_allow(&["optimize", "inspect", "cyc_1"]);
        assert_allow(&["optimize", "explain-missing-data"]);
        assert_reject(&["optimize", "unlock", "cyc_1"], "not allowed over remote cli");
    }

    #[test]
    fn optimizer_run_unknown_flag_is_rejected() {
        assert_reject(
            &[
                "optimize",
                "run",
                "--session-id",
                "ui-01",
                "--real-broker",
                "true",
            ],
            "supported remote cli template",
        );
    }

    #[test]
    fn eval_run_is_allowed_without_devmode() {
        assert_allow(&[
            "eval",
            "run",
            "--strategy",
            "abc",
            "--scenario",
            "sc_1",
            "--mode",
            "backtest",
        ]);
    }

    #[test]
    fn strategy_and_scenario_read_paths_are_allowed_without_devmode() {
        assert_allow(&["strategy", "show", "st_1"]);
        assert_allow(&["strategy", "validate", "st_1", "--scenario", "sc_1"]);
        assert_allow(&["scenario", "show", "sc_1"]);
        assert_allow(&["scenario", "select", "--asset", "BTC/USD", "--count", "4"]);
    }

    #[test]
    fn unknown_subcommand_is_rejected() {
        assert_reject(&["not-a-command"], "not a supported remote cli subcommand");
    }

    #[test]
    fn help_and_doctor_are_allowed() {
        assert_allow(&["help"]);
        assert_allow(&["doctor", "--json"]);
    }

    #[test]
    fn dashboard_subcommand_is_rejected() {
        assert_reject(&["dashboard", "serve"], "not allowed over remote cli");
    }

    #[test]
    fn mcp_subcommand_is_rejected() {
        assert_reject(&["mcp", "stdio"], "not allowed over remote cli");
    }

    #[test]
    fn fire_trade_subcommand_is_rejected() {
        assert_reject(&["fire-trade"], "not allowed over remote cli");
    }

    #[test]
    fn close_position_subcommand_is_rejected() {
        assert_reject(
            &["close-position", "--asset", "BTC/USD"],
            "not allowed over remote cli",
        );
    }

    #[test]
    fn destructive_nested_commands_are_rejected() {
        assert_reject(
            &["bars", "rm", "--asset", "BTC/USD"],
            "not allowed over remote cli",
        );
        assert_reject(&["bars", "gc"], "not allowed over remote cli");
        assert_reject(
            &["provider", "remove", "--name", "openrouter"],
            "not allowed over remote cli",
        );
        assert_reject(&["provider", "add", "--name", "x"], "not allowed over remote cli");
    }

    #[test]
    fn provider_refresh_models_is_allowed_remotely() {
        // 7848bf3e unblocked provider refresh-models alongside strategy
        // draft authoring: refreshing the model catalog is idempotent and
        // read-only against external state.
        assert_allow(&["provider", "refresh-models"]);
    }

    #[test]
    fn authoring_and_admin_nested_commands_are_rejected() {
        for parts in [
            &["scenario", "rm", "sc_1"][..],
            &["scenario", "classify", "--all"][..],
            &["scenario", "set-regime", "sc_1", "--regime", "trend"][..],
            &["strategy", "set-pipeline", "st_1", "--kind", "single"][..],
            &["strategy", "migrate-agents"][..],
            &["experiment", "new", "--name", "remote-test"][..],
            &["experiment", "create", "--name", "remote-test"][..],
            &["experiment", "update", "exp_1", "--conclusion", "done"][..],
            &["example", "seed"][..],
            &["obs", "retention", "set", "--mode", "full-debug"][..],
            &["obs", "retention", "clear"][..],
            &["obs", "janitor", "run"][..],
            &["store", "migrate"][..],
        ] {
            assert_reject(parts, "not allowed over remote cli");
        }
    }

    #[test]
    fn authoring_paths_are_allowed_remotely() {
        // 7848bf3e: scenario create/clone/archive and strategy agent
        // attach/detach are part of trusted-Tailscale remote authoring.
        assert_allow(&["scenario", "create", "--name", "remote-test"]);
        assert_allow(&["scenario", "clone", "sc_1", "--name", "copy"]);
        assert_allow(&["scenario", "archive", "sc_1"]);
        assert_allow(&["strategy", "add-agent", "st_1", "ag_1", "--role", "trader"]);
        assert_allow(&["strategy", "remove-agent", "st_1", "--role", "trader"]);
    }

    #[test]
    fn top_level_init_is_rejected() {
        assert_reject(&["init", "--dry-run"], "not allowed over remote cli");
    }

    // Real-money launch verb is local-only — must never execute over the
    // remote CLI API (bypasses broker credential isolation + operator ack).
    #[test]
    fn live_real_money_subcommand_is_rejected_over_remote_cli() {
        // Testnet variant — still denied: the remote CLI has no interactive
        // terminal for operator confirmation and no way to gate on
        // --i-understand-real-money safely.
        assert_reject(
            &[
                "live",
                "--venue",
                "byreal",
                "--network",
                "testnet",
                "--strategy",
                "st_01",
                "--display-name",
                "remote-test",
                "--asset",
                "BTC/USD",
                "--capital",
                "1000",
                "--bar-limit",
                "50",
            ],
            "not allowed over remote cli",
        );
        // Mainnet variant.
        assert_reject(
            &[
                "live",
                "--venue",
                "byreal",
                "--network",
                "mainnet",
                "--i-understand-real-money",
                "--strategy",
                "st_01",
                "--display-name",
                "remote-mainnet",
                "--asset",
                "BTC/USD",
                "--capital",
                "5000",
                "--time-limit-secs",
                "3600",
            ],
            "not allowed over remote cli",
        );
    }

    // ── write-path gaps we still want blocked remotely ───────────────────

    #[test]
    fn agent_create_is_allowed_remotely() {
        // 7848bf3e unblocked remote draft authoring: `strategy create
        // --prompt` creates agents atomically, so standalone `agent create`
        // passes through the same trusted-Tailscale policy.
        assert_allow(&["agent", "create", "--name", "remote-agent"]);
    }

    #[test]
    fn strategy_create_is_allowed_remotely() {
        assert_allow(&["strategy", "create", "--name", "remote-strategy"]);
        assert_allow(&["strategy", "new", "--name", "remote-strategy"]);
    }

    #[test]
    fn agent_read_only_paths_are_allowed() {
        // get (alias show) — reads a single agent by id
        assert_allow(&["agent", "get", "ag_1"]);
        // ls (alias list) — read-only listing
        assert_allow(&["agent", "ls"]);
        // lint — read-only diagnostic scan
        assert_allow(&["agent", "lint"]);
    }
}
