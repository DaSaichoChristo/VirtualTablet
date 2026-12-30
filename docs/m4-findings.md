# M4 input findings and pinned testability behavior

_Status: host implementation notes. Real-device acceptance items remain in
`docs/verification/m4-plan.md`._

## Hyprland 0.57.2 backend spike result

- Cursor movement uses the Hyprland command socket
  `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock` with
  `dispatch hl.dsp.cursor.move({ x = X, y = Y })` (the legacy `movecursor`
  dispatcher fails on 0.57.2). The command socket is one-request-per-connection,
  so the backend opens a fresh connection per command (no `hyprctl` subprocess
  per event). Startup capability probing is read-only:
  `repl return type(hl.dsp.cursor.move)` must return a function; no cursor
  movement is performed by the probe.
- Stylus output association is attempted at runtime with
  `eval hl.device({ name = "Virtual Tablet Stylus", output = "<vt-pid-hex>" })`
  before advertising `pen`. If association is unavailable, the host falls back
  to `layout` mapping over the desktop layout bounding box and logs that mode.
- Input devices are host-run-scoped uinput objects; fake-sink runs never open
  `/dev/uinput` or the Hyprland IPC socket.

## Pin 1 — deterministic fake-sink geometry

For `--source test-pattern --no-adb --input-sink fake --input-log PATH`, there
is no Hyprland output to query. The host pins a synthetic virtual output at
origin `0,0` with the negotiated stream dimensions, scale `1`:

```text
output rect = { x: 0, y: 0, width: stream_width, height: stream_height }
layout bounds = same rect
pen mapping   = output
```

The host logs the pinned geometry before granting input:

```text
input: pen mapping=output rect=0,0,<stream_width>,<stream_height>
```

Mappings are therefore exact and assertable in device-free tests:

```text
pointer_move x = clamp(floor(nx * stream_width),  0, stream_width  - 1)
pointer_move y = clamp(floor(ny * stream_height), 0, stream_height - 1)
tablet       x = clamp(floor(nx * stream_width),  0, stream_width  - 1)
tablet       y = clamp(floor(ny * stream_height), 0, stream_height - 1)
```

Example for a `320x240` test-pattern stream:
`(nx, ny) = (0.5, 0.5)` maps to `(160, 120)` and `(0.25, 0.75)` maps to
`(80, 180)` for both pointer and tablet actions.

Covered by `host/tests/m4_input.rs::fake_sink_records_touch_pen_actions_and_counters`.

## Pin 2 — deterministic backend-unavailable simulation

`start` accepts:

```text
--force-no-input touch|pen|all
```

The equivalent environment variable `VT_FAKE_NO_INPUT=touch|pen|all` is used
when the flag is absent. This override is intentionally distinct from
`--input off`:

- `--input off` is a user hard-disable: backend status is `disabled`, no probe
  or grant occurs, and no input actions are emitted.
- `--force-no-input` simulates backend probing failure: the selected backend
  capability is forced unavailable while video and the remaining tools keep
  working. The backend marker reports the missing tool(s) as `unavailable`,
  e.g. `input: backend touch=unavailable pen=unavailable eraser=no
  max_contacts=10 status=unavailable reason=forced unavailable by
  --force-no-input all`, and `stream_start.input` is omitted (or narrowed to
  the still-available tool for `touch`/`pen` partial overrides). No real
  pointer/tablet device is created for a forced-unavailable backend.

Covered by `host/tests/m4_input.rs::force_no_input_reports_unavailable_and_keeps_video_streaming`
and the unit tests in `host/src/input/host.rs`.
