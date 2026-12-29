#!/usr/bin/env python3
"""Verify native buffer RGB pixels and real Vim input in an isolated X11 window.

Run with xvfb-run, passing --binary, --app ember|frost, and --output.
Requires Vim, xdotool, ImageMagick import and Pillow. No user config is read.
The GUI color deliberately differs from ctermfg while termguicolors is off.
"""
import argparse
import json
import os
from pathlib import Path
import signal
import subprocess
import time

from PIL import Image, ImageChops, ImageGrab
from native_x11_capture import X11StripCapture
from native_vim_snapshot import VIM_RENDER_SAMPLE, FixtureSnapshotReader, validate_geometry


def wait_for(probe, label, process, timeout=25):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = probe()
        if value:
            return value
        if process.poll() is not None:
            raise RuntimeError(f"{label}: application exited {process.returncode}")
        time.sleep(0.08)
    raise RuntimeError("Timed out: " + label)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--app", choices=("ember", "frost"), required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(mode=0o700, parents=True, exist_ok=False)
    for folder in ("config", "state", "data", "cache", "runtime", "project"):
        (out / folder).mkdir(mode=0o700)
    config = out / "config" / args.app
    config.mkdir(mode=0o700)
    (config / "config.toml").write_text(
        'font_size = 20.0\ninitial_width = 1400.0\ninitial_height = 950.0\n'
        'terminal_mode = "normal"\nrestore_session = false\n'
        + ('app_renderer = "wgpu"\nui_font_size = 14.0\njsh_update_check = "never"\n' if args.app == "ember" else ''),
        encoding="utf-8",
    )
    (config / "config.toml").chmod(0o600)
    # Keep project discovery inside the fixture even when --output lives
    # below a real repository (or a sandbox's ancestor .git placeholder).
    # Search must never discover this script's own fixed no-match query.
    (out / "project" / "Makefile").write_text("", encoding="utf-8")
    source = out / "project" / "native-buffer.txt"
    original = "GUI_TRUECOLOR_19C3A7\nASCII -> != ==\n中文与组合字 e\u0301\nStyled_underlines\n"
    source.write_text(original, encoding="utf-8")
    state_file = out / "vim-state.json"
    vimrc = out / "fixture.vim"
    quoted = lambda value: "'" + str(value).replace("'", "''") + "'"
    vimrc.write_text(
        "set nocompatible viminfofile=NONE noswapfile nomore notermguicolors\n"
        "set runtimepath=$VIMRUNTIME packpath= noloadplugins\n"
        "set nowrap mouse=a virtualedit=block laststatus=0 nonumber norelativenumber\n"
        "set nospell nolist conceallevel=0\n"
        f"nnoremap <silent> <C-S> <Cmd>call writefile(['raw_ctrl_s'], {quoted(out / 'raw-control-s.txt')}, 'a')<CR>\n"
        "syntax on\n"
        "highlight Normal guifg=#ccddee guibg=#101820 ctermfg=15 ctermbg=1\n"
        "highlight NativeRgb guifg=#19c3a7 guibg=#112233 ctermfg=196 ctermbg=21 gui=bold\n"
        "highlight NativeDecoration guifg=#e9c46a guibg=#101820 guisp=#e83967 gui=italic,undercurl ctermfg=196\n"
        "augroup native_buffer_fixture\n"
        "autocmd!\n"
        "autocmd CmdlineEnter,CmdlineChanged * let g:native_fixture_cmdline = getcmdline()\n"
        "autocmd CmdlineLeave * let g:native_fixture_cmdline = ''\n"
        "autocmd BufEnter * syntax match NativeRgb /^GUI_TRUECOLOR.*/\n"
        "autocmd BufEnter * syntax match NativeDecoration /^Styled_underlines/\n"
        "augroup END\n"
        "function! NativeFixtureRender() abort\n"
        f"{VIM_RENDER_SAMPLE}"
        "let first = get(get(frame, 'windows', []), 0, {})\n"
        "return {'mode': get(frame, 'mode', ''), 'topline': get(first, 'topline', 0), 'cursor': get(frame, 'cursor', {}), 'completion': get(frame, 'completion', {}), 'views': map(copy(get(frame, 'windows', [])), {_, w -> w.view}), 'supported': frame.supported, 'reason': frame.fallback_reason, 'rows': frame.rows, 'columns': frame.columns, 'leftcol': get(frame, 'leftcol', 0), 'native_pointer': get(first, 'native_pointer', 0), 'native_scroll': get(first, 'native_scroll', 0), 'scroll_ack': get(first, 'scroll_ack', 0)}\n"
        "endfunction\n"
        "function! NativeFixtureComplete() abort\n"
        "call complete(1, [{'word': 'alpha_native', 'menu': 'GUI completion'}, {'word': 'beta_native', 'menu': 'GUI completion'}, {'word': 'gamma_native', 'abbr': nr2char(20013).nr2char(25991), 'menu': 'GUI completion'}])\n"
        "return ''\n"
        "endfunction\n"
        "inoremap <silent> <F8> <Cmd>call NativeFixtureComplete()<CR>\n"
        "let g:native_fixture_sample_seq = 0\n"
        "function! NativeFixtureState(timer) abort\n"
        "let g:native_fixture_sample_seq += 1\n"
        f"call writefile([json_encode({{'sample_seq': g:native_fixture_sample_seq, 'termguicolors': &termguicolors, 'mode': mode(), 'cmdline': get(g:, 'native_fixture_cmdline', ''), 'pumvisible': pumvisible(), 'selected': get(complete_info(['selected']), 'selected', -1), 'windows': winnr('$'), 'quickfix_size': len(getqflist()), 'quickfix_title': get(getqflist({{'title': 1}}), 'title', ''), 'screen_columns': &columns, 'screen_rows': &lines, 'line': line('.'), 'column': col('.'), 'topline': line('w0'), 'text': getline('.'), 'completion_line': getline(2), 'modified': &modified, 'leftcol': winsaveview().leftcol, 'render': NativeFixtureRender()}})], {quoted(str(state_file) + '.tmp')})\n"
        f"call rename({quoted(str(state_file) + '.tmp')}, {quoted(state_file)})\n"
        "endfunction\n"
        "call timer_start(60, function('NativeFixtureState'), {'repeat': -1})\n",
        encoding="utf-8",
    )
    env = os.environ.copy()
    env.pop("WAYLAND_DISPLAY", None)
    env.update({
        "XDG_CONFIG_HOME": str(out / "config"), "XDG_STATE_HOME": str(out / "state"),
        "XDG_DATA_HOME": str(out / "data"), "XDG_CACHE_HOME": str(out / "cache"),
        "XDG_RUNTIME_DIR": str(out / "runtime"),
        "VIMINIT": "execute 'source ' . fnameescape(" + quoted(vimrc) + ")",
        "WGPU_BACKEND": "gl", "LIBGL_ALWAYS_SOFTWARE": "1", "WINIT_UNIX_BACKEND": "x11",
    })
    env.pop("GVIMINIT", None)
    env.pop("JTERM_VIM9_BIN", None)
    log = (out / "application.log").open("w")
    wheel_capture = None
    app = subprocess.Popen([str(args.binary.resolve()), "--ide", str(source)], env=env, stdout=log, stderr=log)
    def xdo(*parts, timeout=4):
        result = subprocess.run(["xdotool", *map(str, parts)], env=env, text=True, capture_output=True, timeout=timeout)
        if result.returncode and parts[0] != "search":
            raise RuntimeError("xdotool " + " ".join(map(str, parts)) + ": " + result.stderr)
        return result
    state_reader = FixtureSnapshotReader(state_file, validate_geometry)
    def state():
        return state_reader.poll() or {}
    def fresh_state(label):
        return state_reader.fresh(app, label)
    def geometry_observation(predicate):
        # Each geometry decision and its returned record use the same sample.
        snapshot = state()
        return snapshot if snapshot and predicate(snapshot) else None
    def capture(name):
        image = out / f"{name}.png"
        subprocess.run(["import", "-window", str(window), str(image)], env=env, check=True, timeout=5)
        return Image.open(image).convert("RGB")
    def color_count(name, rgb=(0x19, 0xc3, 0xa7)):
        image = capture(name)
        counts = image.getcolors(image.width * image.height) or []
        return sum(count for count, color in counts if color == rgb)
    def native_geometry(name, columns, rows):
        snapshot = state()
        frame = snapshot.get("render", {})
        return (snapshot.get("screen_columns") == columns and snapshot.get("screen_rows") == rows
                and frame.get("columns") == columns and frame.get("rows") == rows
                and frame.get("supported") and color_count(name) > 30)
    def color_regions(name):
        image = capture(name)
        pixels = image.get_flattened_data() if hasattr(image, "get_flattened_data") else image.getdata()
        spots = [(i % image.width, i // image.width) for i, color in enumerate(pixels)
                 if color == (0x19, 0xc3, 0xa7)]
        def groups(axis):
            values = sorted({point[axis] for point in spots})
            result = []
            for value in values:
                if not result or value - result[-1][1] > 35:
                    result.append([value, value])
                else:
                    result[-1][1] = value
            return result
        xs, ys = groups(0), groups(1)
        panes = {}
        for x, y in spots:
            xi = next(i for i, (lo, hi) in enumerate(xs) if lo <= x <= hi)
            yi = next(i for i, (lo, hi) in enumerate(ys) if lo <= y <= hi)
            key = f"{xi},{yi}"
            panes[key] = panes.get(key, 0) + 1
        return {"pixels": len(spots), "x_regions": xs, "y_regions": ys, "panes": panes}
    def presented_color_regions(name):
        # Vim's fixture acknowledgement can precede native presentation. Wait
        # only for actual RGB pixels, not until incorrect geometry looks right.
        regions = color_regions(name)
        return regions if regions["pixels"] > 30 and regions["x_regions"] and regions["y_regions"] else None
    def native_splits(name, horizontal_regions, vertical_regions):
        regions = color_regions(name)
        expected_panes = horizontal_regions + vertical_regions - 1
        return regions if (len(regions["x_regions"]) == horizontal_regions
                           and len(regions["y_regions"]) == vertical_regions
                           and len(regions["panes"]) == expected_panes
                           and all(count > 30 for count in regions["panes"].values())) else None

    def painted_fallback(name, leftcol, reason):
        # Entering an Ex command also temporarily hides native RGB. Require
        # Vim and the bridge to agree on the requested normal-mode viewport
        # before accepting the independently captured compatibility pixels.
        sample = state()
        frame = sample.get("render", {})
        if (sample.get("mode") != "n" or frame.get("mode") != "n"
                or sample.get("leftcol") != leftcol or frame.get("leftcol") != leftcol
                or frame.get("supported") is not False or reason not in frame.get("reason", "")):
            return None
        return frame if color_count(name) == 0 else None

    def focused_form(name, unavailable=False):
        image = capture(name)
        # Iced applies the dark theme's primary-strong border only after
        # focusing the input. Both centered forms span at least 540 px.
        center = image.width // 2
        edges = [y for y in range(image.height)
                 if all(image.getpixel((center + dx, y)) == (107, 117, 255)
                        for dx in (-220, 0, 220))]
        if len(edges) < 2 or edges[-1] - edges[0] < 20:
            return False
        if unavailable:
            # The unavailable command adds a red reason below the field.
            # Its antialiased text and the field must share the same frame.
            bottom = edges[-1]
            reason = image.crop((center - 320, bottom, center + 320, bottom + 40))
            return any(r > max(g, b) + 70 for r, g, b in reason.getdata())
        return True

    def open_form(shortcut, name):
        xdo("key", shortcut)
        if args.app == "frost":
            wait_for(lambda: focused_form(name), "focused " + name, app)

    def command(value):
        xdo("key", "Escape")
        # xdotool deliberately delays each injected character. Long diagnostic
        # commands need their typing duration in addition to process overhead;
        # retain a finite deadline and the exact-command observation below.
        typed = ":" + value
        xdo("type", "--clearmodifiers", "--delay", "8", typed,
            timeout=min(60, 4 + len(typed) * 0.016))
        # Type once and observe Vim's exact pending command before executing it.
        # A dropped character must fail here, rather than run a different Ex
        # command and later masquerade as a wheel/rendering failure.
        def exact_pending_command():
            snapshot = state()
            return snapshot.get("mode") == "c" and snapshot.get("cmdline") == value
        wait_for(exact_pending_command, "exact pending Ex command: " + value, app)
        xdo("key", "Return")
    report = {}
    try:
        windows = wait_for(lambda: xdo("search", "--onlyvisible", "--pid", app.pid).stdout.strip(), "mapped window", app)
        window = windows.splitlines()[0]
        xdo("windowfocus", "--sync", window)
        wait_for(lambda: state().get("termguicolors") == 0, "Vim notermguicolors fixture", app)
        report["native_rgb_pixels"] = wait_for(lambda: color_count("native") > 30 and color_count("native"), "GUI RGB pixels", app)
        # These are real plugin decorations, not syntax rules or ANSI colors.
        command("highlight NativePlugin guifg=#f1a234 guibg=#304050 guisp=#ee3344 gui=italic,undercurl ctermfg=196 ctermbg=21")
        plugin_rgb = (0xf1, 0xa2, 0x34)
        for kind, expression in (("regex", "matchadd('NativePlugin', 'ASCII')"),
                                 ("position", "matchaddpos('NativePlugin', [[3,1,6]])")):
            command("let g:native_plugin = " + expression)
            report["plugin_" + kind + "_rgb_pixels"] = wait_for(
                lambda: state().get("render", {}).get("supported")
                and color_count("plugin-" + kind, plugin_rgb) > 15
                and color_count("plugin-" + kind, plugin_rgb),
                "native plugin " + kind + " GUI pixels", app)
            assert source.read_text(encoding="utf-8") == original
            assert state().get("modified") == 0
            command("call matchdelete(g:native_plugin)")
            wait_for(lambda: state().get("render", {}).get("supported")
                     and color_count("plugin-" + kind + "-removed", plugin_rgb) == 0,
                     "removed plugin " + kind + " paint", app)
        # The fixture has no language service: Enter on >format must retain
        # the modal. Replacing its query and immediately confirming a real
        # split proves both unavailable ownership and latest-query dispatch.
        open_form("ctrl+shift+p", "palette-format-ready")
        xdo("type", "--clearmodifiers", "--delay", "0", ">format")
        xdo("key", "Return")
        if args.app == "frost":
            wait_for(lambda: focused_form("palette-unavailable-format", unavailable=True),
                     "unavailable format keeps the command field focused", app)
        else:
            time.sleep(0.15)
            capture("palette-unavailable-format")
        xdo("key", "ctrl+a")
        xdo("type", "--clearmodifiers", "--delay", "0", ">vertical split")
        xdo("key", "Return")
        wait_for(lambda: state().get("windows") == 2, "typed command palette vertical split", app)
        assert state().get("modified") == 0
        assert source.read_text(encoding="utf-8") == original
        report["command_palette_unavailable_and_same_batch_filter"] = "passed"
        wait_for(lambda: native_splits("palette-split-focus", 2, 1),
                 "native split focus after palette command", app)
        command("only")
        wait_for(lambda: state().get("windows") == 1, "return from command palette split", app)
        open_form("ctrl+shift+p", "palette-save-ready")
        xdo("type", "--clearmodifiers", "--delay", "0", ">save")
        xdo("key", "Escape")
        xdo("key", "g", "g", "0", "i")
        xdo("type", "--clearmodifiers", "--delay", "0", "palette-focus:")
        xdo("key", "Escape")
        wait_for(lambda: state().get("text") == "palette-focus:" + original.splitlines()[0],
                 "palette Escape returns keyboard ownership to Vim", app)
        command("undo")
        wait_for(lambda: state().get("text") == original.splitlines()[0] and state().get("modified") == 0,
                 "palette focus probe undo", app)
        report["command_palette_escape_focus"] = "passed"
        if args.app == "frost":
            # Use real quickfix data to exercise severity, relative paths and
            # the ownership-checked no-results state in the native tool dock.
            command("call setqflist([], 'r', {'title': 'Native diagnostic fixture', 'context': {'source': 'build'}, 'items': [{'filename': expand('%:p'), 'lnum': 1, 'col': 2, 'type': 'E', 'text': 'Error detail: check this source expression'}, {'filename': expand('%:p'), 'lnum': 2, 'col': 1, 'type': 'W', 'text': 'Warning detail: review this statement'}, {'filename': expand('%:p'), 'lnum': 3, 'col': 1, 'type': 'I', 'text': 'Information detail: Unicode source is preserved'}]})")
            wait_for(lambda: state().get("quickfix_size") == 3, "diagnostic fixture published", app)
            xdo("key", "ctrl+shift+j")
            severity_pixels = {}
            for severity, rgb in (("error", (226, 129, 114)), ("warning", (225, 190, 106)),
                                  ("information", (133, 183, 231))):
                severity_pixels[severity] = wait_for(
                    lambda rgb=rgb: color_count("diagnostics-severity", rgb) > 10
                    and color_count("diagnostics-severity", rgb), "colored " + severity + " label", app)
            report["diagnostic_severity_pixels"] = severity_pixels
            no_query = "__native_fixture_no_matching_source_7491__"
            open_form("ctrl+shift+f", "empty-search-ready")
            xdo("type", "--clearmodifiers", "--delay", "0", no_query)
            xdo("key", "Return")
            wait_for(lambda: state().get("quickfix_title") == "Search: " + no_query
                     and state().get("quickfix_size") == 0, "empty search owns current quickfix", app)
            time.sleep(0.2)
            capture("search-empty")
            report["empty_project_search"] = "passed"
            command("call setqflist([], 'r', {'title': '', 'items': []})")
            wait_for(lambda: state().get("quickfix_title") == "", "quickfix fixture cleared", app)
            before_dock_close = fresh_state("complete geometry before closing tool dock")
            xdo("key", "ctrl+shift+j")
            # Closing the tool dock resizes the PTY asynchronously. Do not
            # inject the wheel fixture's Ex command while Vim handles SIGWINCH.
            # Both Vim's geometry and its native frame must acknowledge the
            # enlarged editor; an old, internally consistent frame is not enough.
            def closed_dock_geometry():
                snapshot = state()
                frame = snapshot.get("render", {})
                return snapshot if (snapshot.get("screen_rows", 0) > before_dock_close["screen_rows"]
                                    and snapshot.get("screen_columns") == before_dock_close["screen_columns"]
                                    and frame.get("rows") == snapshot.get("screen_rows")
                                    and frame.get("columns") == snapshot.get("screen_columns")
                                    and frame.get("supported")) else None
            acknowledged = wait_for(closed_dock_geometry, "Vim and native frame acknowledge closed tool dock", app)
            report["dock_close_geometry"] = {"before": before_dock_close["screen_rows"],
                                             "after": acknowledged["screen_rows"]}
        # Trace a real wheel notch through window pixels in a disposable Vim
        # buffer. A distinctive source line supplies the visual position oracle.
        command("enew | call setline(1, map(range(1,200), {_, n -> printf('WHEEL_%03d native scroll', n)})) | setlocal nowrap scrolloff=0")
        # A restored Normal frame and an Insert frame have the same source
        # highlight. Only the mode-specific GUI caret proves which is painted.
        command("let g:saved_wheel_cursor = &guicursor | highlight WheelNormal guibg=#e1a273 gui=NONE | highlight WheelInsert guibg=#73a2e1 gui=NONE")
        command("set guicursor=n-v:block-WheelNormal,i:hor15-WheelInsert,a:blinkon0")
        command("syntax match NativePlugin /^WHEEL_065.*/ | nnoremap <LeftMouse> <Nop>| normal! 50Gzt")
        geometry = dict(line.split("=", 1) for line in xdo("getwindowgeometry", "--shell", window).stdout.splitlines() if "=" in line)
        box = (int(geometry["X"]), int(geometry["Y"]),
               int(geometry["X"]) + int(geometry["WIDTH"]), int(geometry["Y"]) + int(geometry["HEIGHT"]))
        wheel_images = []
        def wheel_y(name):
            # The first full frame establishes the exact colored source line.
            # Timed reads then retain an X11 connection and capture only that
            # line's 64-pixel column, with the full original vertical extent.
            image = (wheel_capture.capture() if wheel_capture is not None else
                     ImageGrab.grab(bbox=box, xdisplay=env["DISPLAY"]).convert("RGB"))
            # While waiting for the source keep only its most recent image.
            if wheel_images and wheel_images[-1][0] == name:
                wheel_images.pop()
            wheel_images.append((name, image))
            mask = None
            for channel, value in zip(image.split(), (0x30, 0x40, 0x50)):
                part = channel.point([255 if v == value else 0 for v in range(256)])
                mask = part if mask is None else ImageChops.multiply(mask, part)
            bounds = mask.getbbox()
            return bounds[1] if bounds is not None else None

        def wheel_view(mode, topline, before_ack=None):
            sample = state()
            render = sample.get("render", {})
            if (sample.get("mode") == render.get("mode") == mode
                    and sample.get("topline") == render.get("topline") == topline
                    and render.get("supported") and render.get("native_scroll")
                    and not render.get("native_pointer")):
                if before_ack is not None:
                    # A PTY scroll can reach the same topline without any
                    # native animation. Never accept that as a wheel reply.
                    ack = render["scroll_ack"]
                    assert ack > before_ack, ("native wheel was not acknowledged", mode, before_ack, ack)
                return sample
            return None

        def painted_wheel_source(prefix, mode, expected_y):
            sample = wheel_view(mode, 50)
            if not sample:
                return None
            y = wheel_y(prefix + "-before")
            if y is None or (expected_y is not None and y != expected_y):
                return None
            # The first cell and the highlighted source line must belong to
            # one captured image. A PTY frame cannot supply the GUI colors.
            image = wheel_images[-1][1]
            caret = {"n": (0xe1, 0xa2, 0x73), "i": (0x73, 0xa2, 0xe1)}[mode]
            if any(image.getpixel((x, row)) == caret for row in range(32) for x in range(32)):
                return sample, y
            return None

        def trace_notch(prefix, mode, expected_y=None):
            nonlocal wheel_capture
            xdo("mousemove", "--window", window, "200", "200")
            before, start_y = wait_for(lambda: painted_wheel_source(prefix, mode, expected_y),
                                       "painted native wheel source and caret in " + mode + " mode", app)
            if wheel_capture is None:
                full = wheel_images[-1][1]
                matches = [x for x in range(full.width)
                           if full.getpixel((x, start_y)) == (0x30, 0x40, 0x50)]
                assert matches, "Full frame has no observed wheel highlight"
                left = matches[0]
                right = min(left + 64, matches[-1] + 1)
                strip = (box[0] + left, box[1], box[0] + right, box[3])
                wheel_capture = X11StripCapture(env["DISPLAY"], strip)
                # Compare independent whole-frame and strip observations before
                # injecting any wheel input. No synthetic positions are used.
                assert wheel_y(prefix + "-strip-baseline") == start_y
                report["wheel_capture"] = {"root_box": strip, "window_box": box,
                    "source_rgb": [0x30, 0x40, 0x50], "baseline_y": start_y,
                    "method": "retained X11 root-window XGetImage"}
            before_ack = before["render"]["scroll_ack"]
            started = time.monotonic()
            xdo("click", "--delay", "0", "5")
            trace = []
            # Observe one notch for the same bounded ~350 ms window, now at
            # native frame cadence rather than eight expensive full captures.
            # This is a single gesture, never a retry until an assertion passes.
            while time.monotonic() - started < 0.35:
                trace.append([round(time.monotonic() - started, 4),
                              wheel_y(prefix + "-step-" + str(len(trace)))])
                time.sleep(0.008)
            report["wheel_attempt_" + mode] = {"start_y": start_y, "trace": trace,
                                               "before_ack": before_ack, "before_state": before, "after_state": state()}
            for name, image in wheel_images:
                image.save(out / (name + ".png"))
            after = wait_for(lambda: wheel_view(mode, 53, before_ack),
                             "one wheel notch moves exactly three Vim rows in " + mode + " mode", app)
            report["wheel_attempt_" + mode]["after_state"] = after
            end_y = wheel_y(prefix + "-after")
            assert end_y < start_y, (start_y, trace, end_y)
            row_height = (start_y - end_y) / 3.0
            fractional = [y for _, y in trace if y is not None and end_y < y < start_y
                          and abs((start_y - y) / row_height - round((start_y - y) / row_height)) > 0.08]
            assert fractional, ("wheel moved only by complete Vim rows", mode, start_y, trace, end_y, row_height)
            return {"source_topline": [50, 53], "start_y": start_y,
                    "end_y": end_y, "row_height": row_height,
                    "fractional_positions": fractional, "trace": trace,
                    "virtualedit": "block", "native_pointer": False, "mode": mode,
                    "ack": [before_ack, after["render"]["scroll_ack"]]}
        report["wheel_notch"] = trace_notch("wheel", "n")
        command("normal! 50Gzt")
        xdo("key", "i")
        report["wheel_insert"] = trace_notch("wheel-insert", "i", report["wheel_notch"]["start_y"])
        for name, image in wheel_images:
            image.save(out / (name + ".png"))
        # :nunmap treats a space before | as part of the mapping key.
        command("let &guicursor = g:saved_wheel_cursor | nunmap <LeftMouse>")
        command("bwipeout!")
        wait_for(lambda: state().get("text") == original.splitlines()[0] and state().get("modified") == 0,
                 "return from disposable wheel buffer", app)
        # Exercise the actual GUI caret, not the PTY's DECSCUSR drawing.
        command("let g:saved_gui_cursor = &guicursor | enew | call setline(1, ['M' . nr2char(30028) . 'e' . nr2char(769), ''])")
        command("highlight GuiTestCursor guifg=#102030 guibg=#e1a273 gui=NONE | highlight GuiTestInsert guifg=#102030 guibg=#73a2e1 gui=NONE | highlight GuiTestReplace guifg=#102030 guibg=#aa44dd gui=NONE")
        command("set guicursor=n-v:block-GuiTestCursor,i:ver25-GuiTestInsert,r:hor30-GuiTestReplace,a:blinkon0 | normal! gg0")
        def cursor_region(name, rgb):
            image = capture(name)
            pixels = image.getdata()
            spots = [(i % image.width, i // image.width) for i, color in enumerate(pixels) if color == rgb]
            if not spots:
                return None
            xs, ys = zip(*spots)
            return {"x": min(xs), "y": min(ys), "width": max(xs)-min(xs)+1,
                    "height": max(ys)-min(ys)+1, "pixels": len(spots)}
        def cursor_shape(shape):
            return state().get("render", {}).get("cursor", {}).get("appearance", {}).get("shape") == shape
        block_rgb, insert_rgb, replace_rgb = (0xe1, 0xa2, 0x73), (0x73, 0xa2, 0xe1), (0xaa, 0x44, 0xdd)
        block_cursor = wait_for(lambda: cursor_shape("block") and cursor_region("cursor-block", block_rgb), "native block cursor RGB", app)
        report["cursor_foreground_pixels"] = color_count("cursor-readable-ink", (0x10, 0x20, 0x30))
        assert report["cursor_foreground_pixels"] > 0, "solid block must repaint its glyph in the cursor foreground"
        xdo("key", "Right")

        def painted_wide_cursor():
            # The cursor can still be animating from its single-cell position.
            if state().get("render", {}).get("cursor", {}).get("width") != 2:
                return None
            region = cursor_region("cursor-wide", block_rgb)
            return region if region and region["width"] >= block_cursor["width"] * 1.8 else None

        wide = wait_for(painted_wide_cursor, "wide native cursor covering two cells", app)
        xdo("key", "Left", "i")
        insert_cursor = wait_for(lambda: cursor_shape("vertical") and cursor_region("cursor-insert", insert_rgb), "native insertion bar RGB", app)
        assert insert_cursor["width"] < block_cursor["width"] * 0.6, (block_cursor, insert_cursor)
        assert abs(insert_cursor["height"] - block_cursor["height"]) <= 1, (block_cursor, insert_cursor)
        xdo("key", "Escape", "R")
        replace_cursor = wait_for(lambda: cursor_shape("horizontal") and cursor_region("cursor-replace", replace_rgb), "native replacement underline RGB", app)
        assert replace_cursor["height"] <= block_cursor["height"] * 0.5, (block_cursor, replace_cursor)
        report["native_cursor"] = {"block": block_cursor, "wide": wide, "insert": insert_cursor, "replace": replace_cursor}
        command("set guicursor=a:block-GuiTestCursor-blinkwait250-blinkoff180-blinkon180")
        wait_for(lambda: cursor_shape("block") and state().get("render", {}).get("cursor", {}).get("appearance", {}).get("blinkwait") == 250,
                 "native blink policy", app)
        blink_trace = []
        for _ in range(16):
            image = ImageGrab.grab(bbox=box, xdisplay=env["DISPLAY"]).convert("RGB")
            count = sum(count for count, color in (image.getcolors(image.width*image.height) or []) if color == block_rgb)
            blink_trace.append(count)
            time.sleep(0.04)
        assert any(blink_trace) and 0 in blink_trace, ("native blink never alternated", blink_trace)
        report["native_cursor"]["blink_pixels"] = blink_trace
        command("let &guicursor = g:saved_gui_cursor | bwipeout!")
        wait_for(lambda: state().get("text") == original.splitlines()[0] and state().get("modified") == 0,
                 "return from disposable cursor buffer", app)
        # Completion remains real Vim Insert completion; only the menu's
        # authoritative GUI geometry and colors are drawn by the native host.
        command("let g:saved_completeopt = &completeopt | let g:saved_pumheight = &pumheight | enew | call setline(1, ['GUI_TRUECOLOR_19C3A7', ''] + repeat(['completion context'], 8)) | set completeopt=menuone,noinsert,noselect pumheight=20")
        command("highlight Pmenu guifg=#58d5c9 guibg=#24364a ctermfg=196 ctermbg=21 gui=NONE | highlight PmenuSel guifg=#172536 guibg=#e8b86d ctermfg=46 ctermbg=196 gui=bold | hi! link PmenuMatch Pmenu | hi! link PmenuMatchSel PmenuSel | hi! link PmenuExtra Pmenu | hi! link PmenuExtraSel PmenuSel | normal! 2G0")
        pmenu_rgb, selected_rgb = (0x24, 0x36, 0x4a), (0xe8, 0xb8, 0x6d)
        def completion_open():
            snapshot = state()
            return (snapshot if snapshot.get("pumvisible") == 1
                    and snapshot.get("render", {}).get("supported")
                    and snapshot.get("render", {}).get("completion") else None)
        xdo("key", "i", "F8")
        wait_for(completion_open, "native Insert completion overlay", app)

        def painted_completion():
            # Vim can publish its menu before X11 presents the native frame.
            # Check the buffer on the very frame that shows both menu colors.
            image = capture("completion-native-buffer")
            counts = {rgb: n for n, rgb in image.getcolors(image.width * image.height)}
            background = counts.get(pmenu_rgb, 0)
            foreground = counts.get((0x58, 0xd5, 0xc9), 0)
            if background <= 100 or foreground <= 10:
                return None
            buffer_pixels = counts.get((0x19, 0xc3, 0xa7), 0)
            assert buffer_pixels > 30, "completion must preserve native GUI buffer RGB"
            return background, foreground, buffer_pixels

        (report["completion_menu_rgb_pixels"], report["completion_foreground_rgb_pixels"],
         report["completion_buffer_rgb_pixels"]) = wait_for(
            painted_completion, "painted Pmenu GUI background and foreground", app)
        xdo("key", "ctrl+n")
        wait_for(lambda: completion_open() and state().get("selected") == 0
                 and state().get("text") == "alpha_native", "Ctrl-N selects first Vim completion", app)
        report["completion_selected_rgb_pixels"] = wait_for(
            lambda: color_count("completion-selected", selected_rgb) > 100 and color_count("completion-selected", selected_rgb), "PmenuSel GUI background", app)
        report["completion_selected_foreground_rgb_pixels"] = wait_for(
            lambda: color_count("completion-selected-ink", (0x17, 0x25, 0x36)), "PmenuSel GUI foreground", app)
        xdo("key", "ctrl+n")
        wait_for(lambda: completion_open() and state().get("selected") == 1
                 and state().get("text") == "beta_native", "Ctrl-N selects next Vim completion", app)
        xdo("key", "ctrl+p")
        wait_for(lambda: completion_open() and state().get("selected") == 0
                 and state().get("text") == "alpha_native", "Ctrl-P selects previous Vim completion", app)
        xdo("key", "ctrl+y")
        wait_for(lambda: state().get("pumvisible") == 0 and state().get("text") == "alpha_native"
                 and state().get("render", {}).get("supported")
                 and not state().get("render", {}).get("completion"), "Ctrl-Y accepts actual completion text", app)
        wait_for(lambda: color_count("completion-accepted", pmenu_rgb) == 0
                 and color_count("completion-selected-cleared", selected_rgb) == 0,
                 "accepted completion removes native overlay", app)
        command("call setline(2, '') | normal! 2G0")
        xdo("key", "i", "F8", "ctrl+n")
        wait_for(lambda: completion_open() and state().get("text") == "alpha_native",
                 "second native completion", app)
        xdo("key", "ctrl+e")
        wait_for(lambda: state().get("pumvisible") == 0 and state().get("text") == ""
                 and not state().get("render", {}).get("completion"), "Ctrl-E restores pre-completion text", app)
        # Hit the second visible candidate using the actual native pixels.
        # Selection must leave Vim's insertion point and text untouched.
        def menu_target(name, rows):
            image = capture(name)
            mask = None
            for channel, value in zip(image.split(), pmenu_rgb):
                part = channel.point([255 if v == value else 0 for v in range(256)])
                mask = part if mask is None else ImageChops.multiply(mask, part)
            bounds = mask.getbbox()
            if bounds is None:
                return None
            return ((bounds[0] + bounds[2]) // 2,
                    int(bounds[1] + (bounds[3] - bounds[1]) * 1.5 / rows))

        def browsing(index, first):
            snapshot = completion_open()
            if not snapshot:
                return False
            menu = snapshot["render"]["completion"]
            return (menu.get("menu_id", 0) > 0 and menu["first"] == first
                    and snapshot["selected"] == index and snapshot["completion_line"] == ""
                    and (snapshot["line"], snapshot["column"]) == (2, 1))

        xdo("key", "F8")
        opened = wait_for(completion_open, "native completion before click", app)
        rows = opened["render"]["completion"]["view"]["rows"]
        assert rows == 3
        target = wait_for(lambda: menu_target("completion-mouse-before", rows),
                          "native completion painted before click", app)
        xdo("mousemove", "--window", window, *target)
        xdo("click", "1")
        wait_for(lambda: browsing(1, 0), "click selects beta without editing or moving the caret", app)
        xdo("click", "5")
        wait_for(lambda: browsing(2, 0), "menu wheel selects gamma without scrolling the buffer", app)
        xdo("key", "ctrl+e")
        wait_for(lambda: geometry_observation(lambda s: not s["pumvisible"] and s["completion_line"] == ""
                                             and s["line"] == 2 and not s["render"].get("completion")),
                 "cancel mouse selection without editing", app)
        report["completion_mouse_selection_cancel"] = "passed"

        # Two visible rows force a real scrollbar. After paging, the same
        # screen row must accept the absolute third item, including its CJK label.
        command("set pumheight=2 | normal! 2G0")
        xdo("key", "i", "F8")
        opened = wait_for(completion_open, "native scrolling completion", app)
        menu = opened["render"]["completion"]
        assert menu["scrollbar"] and menu["view"]["rows"] == 2 and menu["first"] == 0
        target = wait_for(lambda: menu_target("completion-scrollbar", 2), "paged completion pixels", app)
        xdo("mousemove", "--window", window, *target)
        xdo("click", "1")
        wait_for(lambda: browsing(1, 0), "click second row on first page", app)
        xdo("click", "5")
        wait_for(lambda: browsing(2, 1), "scroll to last candidate on second page", app)
        wait_for(lambda: color_count("completion-paged-selection", selected_rgb) > 100,
                 "native selected background after paging", app)
        xdo("click", "--repeat", "2", "--delay", "85", "1")
        wait_for(lambda: geometry_observation(lambda s: not s["pumvisible"] and s["line"] == 2
                                             and s["completion_line"] == "gamma_native"
                                             and not s["render"].get("completion")),
                 "double-click accepts gamma from second page", app)
        report["completion_scrollbar_accept"] = "passed"

        # A custom match highlight still needs Vim's compatibility renderer.
        command("call setline(2, '') | highlight PmenuMatch guifg=#f07080 gui=bold | normal! 2G0")
        xdo("key", "i", "F8")
        report["completion_custom_match_fallback"] = wait_for(
            lambda: geometry_observation(lambda s: s["pumvisible"] == 1
                                         and not s["render"].get("supported", True)
                                         and s["render"].get("reason")),
            "custom completion match highlight uses compatibility", app)["render"]
        wait_for(lambda: color_count("completion-fallback", pmenu_rgb) == 0,
                 "complex completion uses compatibility pixels", app)
        xdo("key", "ctrl+e")
        wait_for(lambda: state().get("pumvisible") == 0, "custom completion cancellation", app)
        command("hi! link PmenuMatch Pmenu | set pumheight=20")
        # Make a narrow active pane: the menu must paint above its separator
        # and the neighboring split, rather than inherit a buffer-window clip.
        command("vsplit | wincmd h | vertical resize 8 | normal! 2G0")
        xdo("key", "i", "F8")
        crossing = wait_for(completion_open, "native completion across split", app)
        menu_view = crossing["render"]["completion"]["view"]
        left_view = min(crossing["render"]["views"], key=lambda view: view["column"])
        assert menu_view["column"] + menu_view["columns"] > left_view["column"] + left_view["columns"], crossing
        report["completion_cross_split_rgb_pixels"] = wait_for(
            lambda: color_count("completion-cross-split", pmenu_rgb) > 100 and color_count("completion-cross-split", pmenu_rgb), "completion paints across active split", app)
        assert report["completion_cross_split_rgb_pixels"] > report["completion_menu_rgb_pixels"] * 0.7
        xdo("key", "ctrl+e")
        wait_for(lambda: state().get("pumvisible") == 0, "split completion cancellation", app)
        command("only | let &completeopt = g:saved_completeopt | let &pumheight = g:saved_pumheight | bwipeout!")
        wait_for(lambda: state().get("text") == original.splitlines()[0] and state().get("modified") == 0
                 and state().get("render", {}).get("supported"), "native buffer recovers after completion", app)
        report["completion_selection_accept_cancel"] = "passed"
        if args.app == "frost":
            # A missing [vim9] section must leave the GUI buffer enabled while
            # giving it the area formerly occupied by persistent IDE controls.
            regions = wait_for(lambda: presented_color_regions("buffer-first"),
                               "restored buffer RGB presentation", app)
            assert regions["x_regions"][0][0] < 80, "Project panel reserved default space"
            assert regions["y_regions"][0][0] < 80, "Toolbar/tabs reserved default space"
            original_state = fresh_state("complete buffer-first geometry")
            original_grid = (original_state["screen_columns"], original_state["screen_rows"])
            xdo("key", "ctrl+shift+e")
            files_grid = wait_for(
                lambda: geometry_observation(lambda sample: sample["screen_columns"] < original_grid[0]),
                "explicit project panel takes columns", app)
            wait_for(lambda: native_geometry("project-panel-open-native", files_grid["screen_columns"], files_grid["screen_rows"]),
                     "native buffer presents the project-panel geometry", app)
            xdo("key", "ctrl+shift+e")
            wait_for(lambda: state().get("screen_columns") == original_grid[0],
                     "closing project panel returns columns", app)
            wait_for(lambda: native_geometry("project-panel-closed-native", *original_grid),
                     "native buffer presents the restored project geometry", app)
            xdo("key", "ctrl+shift+j")
            tools_grid = wait_for(
                lambda: geometry_observation(lambda sample: sample["screen_rows"] < original_grid[1]),
                "explicit tool panel takes rows", app)
            wait_for(lambda: native_geometry("tool-panel-open-native", tools_grid["screen_columns"], tools_grid["screen_rows"]),
                     "native buffer presents the tool-panel geometry", app)
            xdo("key", "ctrl+shift+j")
            wait_for(lambda: state().get("screen_rows") == original_grid[1],
                     "closing tool panel returns rows", app)
            wait_for(lambda: native_geometry("tool-panel-closed-native", *original_grid),
                     "native buffer presents the restored tool geometry", app)
            restored_state = fresh_state("complete restored buffer-first geometry")
            assert (restored_state["screen_columns"], restored_state["screen_rows"]) == original_grid
            report["buffer_first_chrome"] = {
                "default_grid": list(original_grid),
                "project_columns": files_grid["screen_columns"],
                "tool_rows": tools_grid["screen_rows"],
                "restored_grid": [restored_state["screen_columns"], restored_state["screen_rows"]],
            }
        xdo("key", "Escape")
        xdo("type", "--clearmodifiers", "--delay", "20", "ggIsaved_native_")
        wait_for(lambda: state().get("text", "").startswith("saved_native_"), "Vim received insert text", app)
        if args.app == "ember":
            # Pause only this fixture's GUI, not Vim. Escape, native Save and
            # a later delete must share a pending OS batch. Save must neither
            # leak raw Ctrl+S nor be overtaken by that following edit.
            app.send_signal(signal.SIGSTOP)
            try:
                xdo("key", "Escape")
                xdo("key", "ctrl+s")
                xdo("key", "x")
            finally:
                app.send_signal(signal.SIGCONT)
        else:
            xdo("key", "Escape")
            wait_for(lambda: state().get("mode") == "n", "Vim finished Escape", app)
            xdo("key", "ctrl+s")
        wait_for(lambda: source.read_text(encoding="utf-8").startswith("saved_native_"), "real Vim edit and Ctrl+S", app)
        assert not (out / "raw-control-s.txt").exists(), "Native Save leaked raw Ctrl+S into Vim"
        if args.app == "ember":
            wait_for(lambda: state().get("text", "").startswith("saved_nativeGUI_") and state().get("modified") == 1, "same-batch edit follows completed Save", app)
            assert source.read_text(encoding="utf-8").startswith("saved_native_GUI_")
            report["same_batch_save_and_following_input"] = "passed"
            xdo("key", "u")
            wait_for(lambda: state().get("text", "").startswith("saved_native_GUI_"), "undo following delete", app)
        xdo("key", "u")
        wait_for(lambda: state().get("text") == original.splitlines()[0], "Vim undo restored original text", app)
        xdo("key", "ctrl+s")
        wait_for(lambda: source.read_text(encoding="utf-8") == original, "real Vim undo and save", app)
        command("vsplit")
        wait_for(lambda: state().get("windows") == 2, "Vim vertical split", app)
        report["vertical_split_rgb"] = wait_for(
            lambda: native_splits("vertical-splits", 2, 1), "native RGB in both Vim splits", app)
        command("split")
        wait_for(lambda: state().get("windows") == 3, "Vim mixed splits", app)
        report["mixed_split_rgb"] = wait_for(
            lambda: native_splits("mixed-splits", 2, 2), "native RGB in three mixed splits", app)
        # Native input still goes to Vim's active window after a real split move.
        command("wincmd l")
        xdo("type", "--clearmodifiers", "--delay", "20", "ggA_split_edit")
        wait_for(lambda: state().get("text", "").endswith("_split_edit"), "edit in right Vim split", app)
        xdo("key", "Escape")
        wait_for(lambda: state().get("mode") == "n", "right split normal mode", app)
        xdo("key", "ctrl+s")
        wait_for(lambda: source.read_text(encoding="utf-8").splitlines()[0].endswith("_split_edit"),
                 "save from right Vim split", app)
        xdo("key", "u")
        wait_for(lambda: state().get("text") == original.splitlines()[0], "undo split edit", app)
        xdo("key", "ctrl+s")
        wait_for(lambda: source.read_text(encoding="utf-8") == original, "save split undo", app)
        report["split_edit_save_undo"] = "passed"
        resize_state = fresh_state("complete geometry before window resize")
        before_resize = (resize_state["screen_columns"], resize_state["screen_rows"])
        xdo("windowsize", window, 1100, 820)
        resized = wait_for(lambda: geometry_observation(
            lambda sample: (sample["screen_columns"], sample["screen_rows"]) != before_resize),
                           "Vim acknowledged resized PTY geometry", app)
        report["window_resize"] = {"before": list(before_resize),
                                   "after": [resized["screen_columns"], resized["screen_rows"]]}
        report["resized_split_rgb"] = wait_for(
            lambda: native_splits("resized-splits", 2, 2), "native splits after window resize", app)
        # Balance through real Vim before checking zoom. Keeping the old
        # left pane width can leave a narrow right pane horizontally scrolled
        # through half a CJK character, which intentionally uses fallback.
        command("wincmd =")
        command("normal! 0")
        report["balanced_split_rgb"] = wait_for(
            lambda: native_splits("balanced-splits", 2, 2), "balanced native Vim splits", app)
        before_zoom = fresh_state("complete geometry before font zoom")["screen_columns"]
        first_region = report["balanced_split_rgb"]
        xdo("mousemove", "--window", window,
            first_region["x_regions"][0][0] + 12, first_region["y_regions"][0][0] + 30)
        xdo("keydown", "ctrl")
        try:
            xdo("click", 4)
        finally:
            xdo("keyup", "ctrl")
        zoomed = wait_for(lambda: geometry_observation(lambda sample: sample["screen_columns"] < before_zoom),
                          "editor font zoom changed Vim geometry", app)
        report["font_zoom"] = {"before_columns": before_zoom, "after_columns": zoomed["screen_columns"]}
        report["zoomed_split_rgb"] = wait_for(
            lambda: native_splits("zoomed-splits", 2, 2), "native splits at enlarged font", app)
        assert source.read_text(encoding="utf-8") == original, "font zoom must not change the Vim document"
        # A real Vim horizontal scroll can cut through a CJK character.
        # Assert its explicit compatibility reason and that the same windows
        # recover after real Vim input returns the viewport to column zero.
        command("normal! gg0zl")
        report["clipped_cjk_fallback"] = wait_for(
            lambda: painted_fallback("clipped-cjk", 1, "clipped or zero-width"),
            "clipped CJK uses compatibility pixels", app)
        assert fresh_state("complete clipped-CJK state")["leftcol"] == 1
        command("normal! 0")
        report["clipped_cjk_recovery_rgb"] = wait_for(
            lambda: native_splits("clipped-cjk-recovered", 2, 2), "native RGB restored after CJK boundary scroll", app)
        assert fresh_state("complete recovered CJK state")["leftcol"] == 0
        # Plain 'list' can render natively. Activate a real horizontal-edge
        # marker in one split, scrolling two cells to avoid clipping a CJK
        # glyph and accidentally repeating the preceding fallback.
        command("setlocal list listchars=precedes:<")
        command("normal! gg02zl")
        report["listchars_fallback"] = wait_for(
            lambda: painted_fallback("compatible", 2, "listchars horizontal-edge marker"),
            "unsupported listchars edge removed native RGB", app)
        report["fallback_rgb_pixels"] = 0
        command("normal! 0")
        command("setlocal nolist listchars<")
        report["restored_split_rgb"] = wait_for(
            lambda: native_splits("restored-splits", 2, 2), "native splits restored after fallback", app)
        command("only")
        wait_for(lambda: state().get("windows") == 1, "single Vim window", app)
        report["restored_rgb_pixels"] = wait_for(lambda: color_count("restored") > 30 and color_count("restored"), "native RGB restored", app)
        report["vim_state"] = fresh_state("complete final Vim state")
        assert report["vim_state"]["termguicolors"] == 0
        command("qa")
        app.wait(timeout=10)
        assert app.returncode == 0
        report["edit_save_undo"] = "passed"
        report["normal_quit"] = "passed"
        (out / "result.json").write_text(json.dumps(report, indent=2) + "\n")
        print(json.dumps(report, indent=2))
    except BaseException:
        if app.poll() is None:
            app.send_signal(signal.SIGCONT)
            if "window" in locals():
                try:
                    color_count("failure")
                except (OSError, subprocess.SubprocessError) as error:
                    report["failure_screenshot_error"] = str(error)
        try:
            report["vim_state"] = state()
        except (AssertionError, OSError) as error:
            report["vim_state_error"] = str(error)
        report["fixture_sample"] = state_reader.diagnostic()
        (out / "failure-state.json").write_text(json.dumps(report, indent=2) + "\n")
        raise
    finally:
        if wheel_capture is not None:
            wheel_capture.close()
        if app.poll() is None:
            app.send_signal(signal.SIGCONT)
            app.terminate()
            try:
                app.wait(timeout=5)
            except subprocess.TimeoutExpired:
                app.kill()
                app.wait(timeout=5)
        log.close()


if __name__ == "__main__":
    main()
