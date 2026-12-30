# M2 architecture testability and safety review

_Date: 2026-12-29. Owner: Verification team._
_Status: pre-implementation review of `docs/m2-architecture.md` against the existing
M1 host/Android code. M2 is not implemented yet; no device, cargo, gradle, or adb
tests were run for this review._

References: `docs/architecture.md`, `docs/m2-architecture.md`, `protocol/README.md`,
`docs/m0-findings.md`, `docs/m1-findings.md`, `docs/verification/m1-report.md`,
`host/src/*`, `host/tests/server_flow.rs`, `android/app/src/main/java/**`.

## 1. Summary

The M2 design is directionally sound: it names the capture path, keeps protocol v1,
puts capture and encoding behind interfaces, adds ownership-tracked lifecycle state,
and keeps the virtual output alive across tablet reconnects. However, several
externally observable contracts are left vague or unspecified. Verification
depends on those contracts being stable and safe, especially for destructive
lifecycle/cleanup tests.

Highest-priority items to pin down before M2 code freeze:

1. Exact `status`/`stop` CLI contract (exit codes, output fields, stale reporting).
2. Exact log/stat lines for M2 metrics and lifecycle/cleanup actions.
3. Transactional state schema, ownership rules, PID-reuse protection, and a
   way to isolate state for tests.
4. A way to verify real capture content/cursor without a tablet
   (`record --source hyprland` and/or a debug capture/snapshot command).
5. A defined cable-unplug / ADB-loss behavior (does the host wait with the output
   alive, or exit and clean up? What happens on replug?).
6. Defined latency instrumentation endpoints and FIFO mapping when frames are
   dropped.
7. Deterministic `--no-adb` live-capture behavior for device-free loopback tests.

None of these require protocol changes; they are host/lifecycle/testability
contracts. Details and concrete recommendations follow.

## 2. Testability and safety gaps

| ID | Area | Gap in `docs/m2-architecture.md` | Why it matters for verification | Recommendation |
|---|---|---|---|---|
| G1 | `status`/`stop` contract | `status` says "exit 0 if running, nonzero (e.g. 3) if not running. May report stale state." Output format, stale exit code, and `stop` exit codes/output are not pinned. | Script and report need machine-stable fields; `stop` stale/idempotent/refusal paths cannot be asserted reliably against prose. | Pin exact exit codes: `0` running/stop succeeded, `3` not running or stale from `status`, `1` usage/internal error, nonzero `stop` when state is malformed/foreign. Specify stable `key=value` lines or `--json` (fields: state, pid, output, mode, port, serial, source, started_at, uptime_s). See §3. |
| G2 | Log and metrics schema | "Host stats every 5 s should include ..." but no line format or required markers for output create/configure/remove, state write, stale recovery, cleanup, or child encoder lifecycle. | M1 parser relies on exact prefixes (`stream:`, `stream summary:`, `tablet ready:`, `tablet:`). M2 needs equally stable fields to verify 60 fps, latency, cleanup and safety without guessing. | Pin stable one-line key=value metrics and lifecycle markers (§3), preserving M1 prefixes where possible so existing evidence scripts keep working. Log every destructive action with the exact target name/port. |
| G3 | State schema, ownership, transactional writes | Suggested fields only; no exact types/format; not stated whether state is written before or after output create/tunnel add or fsynced. Planned name format allows `vt-<pid>` or `vt-<pid>-<hex>`. No PID-reuse guard. | A SIGKILL between `output create` and state write would leak an untracked output. A state pointing at `DP-2`, `vt-m0`, or a reused PID could cause deletion/kill of an unrelated object. Crash between tunnel add and state write could leak or later remove a foreign tunnel. | Write atomic state (temp+rename+fsync dir) **before** each destructive side effect, with phase flags (`output_created`, `tunnel_added`) and exact values; set flag only after success. Recovery removes only things whose flag was true. Pin generated name format `vt-<pid>-<hex>` (lowercase hex) with strict regex `^vt-[0-9]+-[0-9a-f]{8,}$`. Store `version`, `pid`, `pid_start_ticks`/`boot_id`, `output`, `mode`, `port`, `serial`, `started_at`, `source`. Refuse to touch a state whose schema/name does not match, or whose pid still holds the lock. |
| G4 | State dir isolation | Runtime dir is fixed to `$XDG_RUNTIME_DIR/virtualtablet/` with `/tmp` fallback. | Verification cannot safely test malformed/stale state or force state cleanup without risking a real user state dir; overriding `XDG_RUNTIME_DIR` would also move Hyprland/Wayland sockets and break `hyprctl`/capture. Setting `VT_RUNTIME_DIR` does not help unless the host honours it. | Add `--runtime-dir <dir>` (or a dedicated `VT_STATE_DIR`/`VT_RUNTIME_DIR` env var) that overrides only the state/lock directory, leaving Hyprland/Wayland discovery untouched. Ensure `start`, `status`, and `stop` accept it. |
| G5 | Real capture-to-file / debug capture | `record` "remains synthetic test-pattern capture-to-file" although M2 architecture said "capture-to-file" is needed for verification. There is no command to dump real captured frames (with cursor) to inspect without the tablet. | Capture correctness, cursor overlay, target-only capture, color, and static-content behavior cannot be verified independently of the decoder/tablet; a tablet visual check alone is not reproducible evidence. | Add `vt-host record --source hyprland [--output NAME] [--cursor on|off] --out FILE --seconds N` using the same capture+encode path, validated by `ffprobe` and frame extraction. Prefer also a `vt-host capture`/debug-capture snapshot command (e.g. N raw/PPM/PNG frames to a directory, cursor included/optionally excluded for differential cursor checks). If `record` creates its own temporary output, print its name and remove it on exit; if `--output` attaches to an existing output, never remove it. |
| G6 | Deterministic capture stimulus, cursor position, static cadence | Architecture does not say what content should be on the virtual output for tests, how to place/move a window or cursor onto it, or whether a static desktop still produces 60 screencopy frames/s. | 60 fps steady-state, window readability, cursor visibility, and latency need repeatable content and pointer positions. On Wayland, compositors often produce frames only on damage; static output may not provide 60 frames/s, which would confound fps checks. | Document the verification procedure and/or add a small test aid: e.g., open a deterministic moving/clock window and use Hyprland dispatch to move it/pointer to the virtual output; or add a host debug pattern/clock window option on the virtual output. State expected static-screen behavior explicitly (does capture repeat latest frame at 60 fps or only on damage?) and test both moving and static content. Provide a documented way to place/show the cursor over the virtual output. |
| G7 | ADB loss / cable unplug contract | Architecture says virtual output stays alive across tablet reconnects, and session/capture failure stops the host with clear error; it does not say what host should do when USB/ADB disappears during streaming, whether it keeps waiting, whether it recreates the reverse tunnel on replug, or whether it exits. Yet exit criteria say cleanup verified for ADB loss/unplug. | The test outcome is undefined: a running host with output alive could be "expected" or "orphan". Replug behavior may silently fail if `adb reverse` vanished with the USB transport. Operator-assisted acceptance needs a clear pass/fail rule. | Pin behavior. Recommended for M2: on client disconnect/ADB loss while host is running, end the current session, keep the output/state alive, keep waiting, and log `tablet disconnected`; do not silently spin. Define whether the host must re-add `adb reverse` when the device returns (M2 or M3); if not, acceptance is unplug → observe no hang/crash/stuck stream → SIGINT/`stop`/replug per documented path → verify output/tunnel/state cleanup after host exit. If instead host exits on ADB loss, then it must run full cleanup immediately and exit nonzero/0 per pinned contract. |
| G8 | Signals, exit codes, responsiveness | M1 handled only SIGINT and blocked on encoder stdout; M2 notes Ctrl-C while no frames arrive but does not pin exit codes, signal coverage, or maximum exit latency. | `Ctrl-C`, `SIGTERM`, idle/no-frame stops and `stop` timeout behavior must be checked deterministically; "clean up" without a bound can hang acceptance. | Handle SIGINT/SIGTERM/SIGHUP; log signal name; gracefully clean up and exit `0` within a bounded time (suggest ≤5 s) for SIGINT/SIGTERM/SIGHUP, including while waiting for a client, with no frames, or while encoder is blocked (kill/reap encoder child on stop). `stop` sends SIGTERM, waits up to 5 s, then may SIGKILL only the verified live host pid. Pin expected exit statuses. |
| G9 | Child/thread observability and reconnect teardown | Per-session encoder/capture loop are to be torn down per reconnect, but no log/PID markers are specified. | Verification must prove no leaked encoder children between reconnects and no orphan processes after exit; broad `pgrep ffmpeg` is unsafe/ambiguous on a desktop. | Log `encoder: started pid=<pid>` / `encoder: stopped status=<...>`, `capture: started` / `capture: stopped` and per-session markers. Ensure child is reaped before next accept. Script can then check only descendant PIDs of the host/own run, not global processes. |
| G10 | Latency instrumentation definition | "capture→send latency" and FIFO mapping are described conceptually but endpoints, units, treatment of dropped frames, and output cadence are not pinned; tablet `decode` already measures receipt→dequeued/rendered output. | Without exact endpoints and stable fields, numbers are not comparable across runs or with camera spot-check; drops could misalign FIFO latency if not defined. | Pin: capture timestamp at capture `ready`/frame-complete before handoff; `capture→send` = time from that frame's capture timestamp to completion of socket `write_all` of the corresponding access unit; frames dropped before encoder are not in the FIFO mapping and counted in `capture_drops`; emitted frames map 1:1 with access units in order (no B-frames). Define stats line fields and units (ms, fps, Mbps) and require them even when zero. Include final summary totals/averages/max and capture drop count. |
| G11 | Test injection for safety logic | Only `hyprctl`/`adb` real commands are used; no path override for `hyprctl` (only `--adb`/`--ffmpeg` exist). | Unit/integration tests for "never remove unrelated output/tunnel" and malformed-state refusal cannot run without touching the real Hyprland session or relying solely on live acceptance. | Add `--hyprctl <path>` (or `VT_HYPRCTL`) and keep `--adb`; make recovery logic a library function with unit tests using a fake `hyprctl`/`adb` that logs args. Verify no unexpected `output remove`/`reverse --remove` is ever issued. |
| G12 | Output readiness and failure cleanup | Startup order is described, but no stable readiness/failure markers; `--no-adb` behavior is "may ... or print a clear message"; failure injection paths (missing Hyprland, bad device, encoder spawn failure) are not specified. | Script needs to know when output is created/configured/listening; failure paths can otherwise leave orphan outputs/tunnels/state or hang. | Pin startup log markers with output name/mode/listening/token and a clear nonzero failure message; on any startup error after creating output/tunnel, run full cleanup before exit. Choose and document `--no-adb` live create/configure/capture/listen behavior (recommended) so device-free loopback tests can run. |
| G13 | Output create/configure details | Tolerances for "reach requested width/height/refresh", timeout, behavior if monitor already exists, and how to detect configure failure are not exact. | Flaky or ambiguous mode verification; safety check needs fields to compare (`width`, `height`, `refreshRate`, `scale`). | Document 1920x1200 refresh tolerance (e.g. 59.5–60.5 Hz), configure timeout (2–3 s), poll cadence, and error text handling for `hyprctl eval` (Lua errors may exit 0 with message; parse output and verify monitors JSON). Refuse/rename on existing output collision; never reuse/remove an existing output not created in this run. |
| G14 | `start` without client / stop paths | `--seconds` limits a session, not host wait time; `--once --seconds N` with no client waits indefinitely. Not itself wrong, but acceptance scripts must rely on `stop`/signals. | Scripts need deterministic start/stop for output-lifecycle without a tablet; blocked accept loop behavior matters. | Keep `stop`/signals responsive while waiting in accept loop (≤5 s); document that lifecycle no-client tests use `stop`/SIGINT/SIGTERM; optional `--run-seconds N` could simplify future tests. |
| G15 | Version/help surface | No M2 version convention specified (M1 was `0.1.0-m1`). | Script records APK version/hash; exact expected version should be pinned at freeze. | Pin M2 APK version (e.g. `0.2.0-m2`) in manifest/findings and update script env `VT_EXPECTED_VERSION`; script reports version mismatch as WARN unless set strictly. |
| G16 | Process-wide state and concurrent host attempts | Lock behavior described, but second `start` failure path and whether it changes state/output are not pinned. | Must verify second start fails fast without mutating existing state/output/tunnel. | Make second `start` acquire-lock-first; fail nonzero with message pointing to `status`/`stop`; leave existing state/output/tunnel/child untouched. Log refusal. |

## 3. Recommended stable host contracts for verification

These are suggestions to make M2 acceptance scriptable without changing the wire
protocol. Exact wording can differ if documented before freeze, but the fields and
markers should be stable.

### 3.1 Log markers and metrics

```text
output created: vt-12345-1a2b3c4d
output configured: vt-12345-1a2b3c4d mode=1920x1200@60 scale=1
state: /run/user/1000/virtualtablet/state.json
listening: 127.0.0.1:41234
auth token: <hex>
...
tablet ready: ...
started streaming to tablet (first frame: IDR)
stream: 60.0 fps, 12.02 Mbps, 300 frames total, 0 keyframe request(s), capture_fps=60.0 capture_drops=0 capture_to_send_avg_ms=21.5 capture_to_send_max_ms=48.0
stream summary: 18000 frames, 450.00 MB sent, 300.0 s, 60.0 fps average, capture_drops=0 capture_to_send_avg_ms=21.5 capture_to_send_max_ms=48.0
...
cleanup: removing output vt-12345-1a2b3c4d
cleanup: removing tunnel tcp:41234
cleanup complete
```

Stale recovery and refusal should be explicit, for example:

```text
stale state: pid=12345 output=vt-12345-1a2b3c4d port=41234
stale cleanup: removing output vt-12345-1a2b3c4d
stale cleanup: removing tunnel tcp:41234
stale state cleared
```

A malformed/foreign state must produce a clear refusal line and no destructive
action (`stale state refused: ...`). Logging every destructive action with the
exact target lets verification audit safety from logs as well as snapshots.

### 3.2 `status` example

Human-readable `key=value` line (optionally also `--json`):

```text
status: running pid=12345 output=vt-12345-1a2b3c4d mode=1920x1200@60 port=41234 serial=XCD1101AC825403908 started_at=2026-12-29T20:00:00Z uptime_s=42 source=hyprland
status: stale pid=12345 output=vt-12345-1a2b3c4d mode=1920x1200@60 port=41234 serial=XCD1101AC825403908 started_at=2026-12-29T20:00:00Z
status: stopped
```

Exit `0` when running; exit `3` when stale or stopped; exit `1` for usage/error.

### 3.3 State schema (suggested)

```json
{
  "version": 1,
  "pid": 12345,
  "pid_start_ticks": 98765432,
  "boot_id": "…",
  "output": "vt-12345-1a2b3c4d",
  "mode": "1920x1200@60",
  "scale": 1,
  "port": 41234,
  "serial": "XCD1101AC825403908",
  "source": "hyprland",
  "started_at": "2026-12-29T20:00:00Z",
  "output_created": true,
  "tunnel_added": true
}
```

Rules:

- Write atomically (temp + rename + fsync) before side effects with flags false,
  then update after create/add. On recovery, remove only flagged items.
- `output` must match the strict generated-name regex; reject anything else
  (e.g. `DP-2`, `vt-m0`, arbitrary headless names) without touching it.
- For active process validation, check lock ownership, `/proc/<pid>/cmdline`/exe
  and recorded start ticks/boot id before signalling; if the lock is free, treat
  state as stale and **never signal the recorded pid**.
- `--runtime-dir` override must move only state/lock/state.json, not Wayland or
  Hyprland discovery.

### 3.4 `--no-adb` live mode

Choose deterministic behavior: `vt-host start --source hyprland --no-adb --port 0`
should still create/configure the virtual output, start capture when a client
authenticates, print token/port/listening, and serve protocol v1 on localhost.
This allows a loopback test client (no tablet) to exercise capture→encode→send,
reconnect, and output cleanup, while `--source test-pattern --no-adb` remains the
no-Hyprland path.

## 4. Recommended host features for verification (priority order)

1. **`vt-host status` / `vt-host stop`** with pinned output and exit codes
   (§3.1–§3.2), including stale detection/recovery and foreign-state refusal.
2. **Stable M2 metrics and lifecycle logs** (§3.1), preserving M1 line prefixes;
   include `capture_fps`, `capture_drops`, `capture_to_send_avg_ms`,
   `capture_to_send_max_ms` in periodic and final lines, plus explicit cleanup and
   stale-recovery markers.
3. **Transactional ownership state + `--runtime-dir` override + PID-reuse guard**
   (§3.3), with malformed-state refusal logged and testable.
4. **Capture-to-file and debug-capture**:
   - `vt-host record --source hyprland [--output NAME] [--cursor on|off] --out FILE --seconds N`
     (device-free recording of real virtual output; if it creates its own
     temporary output it prints/removes it; if attaching via `--output`, never
     removes it).
   - Optional `vt-host capture --output NAME --frames N --out-dir DIR` (raw/PPM/PNG
     frames through the same capture path; cursor on by default, `--no-cursor`
     for differential check). This lets verification prove content, cursor
     overlay, target-only capture, color, and dimensions without the tablet or
     encoder.
5. **Deterministic `--no-adb` live behavior** (§3.4), plus a small loopback
   protocol client (can be script/tool) for device-free live capture and
   reconnect tests.
6. **Signal/exit contract**: SIGINT/SIGTERM/SIGHUP graceful exit `0` within ≤5 s
   on every path (accept wait, streaming, no-frame/blocked encoder), with
   complete output/tunnel/child/state cleanup; log signal received and cleanup
   actions. `stop` waits up to 5 s for SIGTERM then may SIGKILL only verified live
   host pid.
7. **Failure cleanup**: any error after output creation or tunnel setup removes
   exactly what this run created, deletes state, reaps children, and exits
   nonzero with a clear error line.
8. **Deterministic test stimulus / cursor test procedure**: documented way to put
   a moving/clock window on the virtual output and place the pointer over it;
   optionally a tiny debug-pattern/clock window mode. Pin static-output capture
   cadence (repeat vs damage-only).
9. **`--hyprctl PATH` override** (and existing `--adb`/`--ffmpeg`) so unit tests
   can inject fake tools and assert exact arguments for create/remove and
   reverse add/remove; keep live acceptance for real integration.
10. **Child/session observability**: log encoder/capture started/stopped and PIDs
    per session so reconnect teardown can be audited without broad process kills.
11. **ADB-loss/unplug contract** pinned in `docs/m2-architecture.md` (wait vs
    exit, replug/tunnel restoration, log lines, cleanup trigger).
12. **Idempotent recovery**: `stop`/`start` succeed when the tracked output or
    tunnel is already gone; report and clear stale state safely.
13. **Version pin**: M2 APK version and host binary version recorded at freeze.
14. **Optional test aid**: host runtime/child process stats (RSS/fd count) or
    periodic checkpoint line for long-soak leak review.
