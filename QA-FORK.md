# MesenCE QA fork

Small changes on top of upstream MesenCE for scripted test runs (`--testRunner` + a Lua script, driven by a harness
such as the translate-retro-game skill's `emu.py`). Behaviour, settings and command line are unchanged.

## Debugger RAM no longer scales with ROM size

Loading any Lua script creates the full debugger, which keeps tables with one entry per byte of every ROM and RAM:
access counters (40 bytes per byte) and the disassembly cache (12 bytes per byte). Upstream builds them with
`std::vector`, which writes every entry and so commits ~52 bytes of RAM per ROM byte: about 1.1 GB for an 18 MB GBA
ROM. The access counters were also memset on every state load and reset, committing them all again.

Here both tables are backed by demand-zero virtual memory (`Utilities/VirtualMemory.h`, `ZeroedArray<T>`): a page
takes physical RAM only once the game touches an address in it, and resetting the counters hands the pages back to
the OS instead of writing zeros. Address space and commit charge are still reserved for the full size; resident
memory (working set) follows what the game actually uses.

## mesen-headless (Headless/)

A second executable for scripted runs: `mesen-headless.exe` (Rust host, `Headless/src/main.rs`, over a small C ABI,
`Headless/headless.cpp`), statically linked to the core: one 7 MB file, no .NET, no window, no settings file.

    mesen-headless ROM --out DIR [--route FILE] [--frames N] [--shot-every N] [--shots 120,600] [--state-in S]
                   [--state-out S] [--state-every N] [--mash N] [--mash-hold N] [--mash-key K] [--saves DIR] [--timeout S]
    mesen-headless ROM --out DIR --lua SCRIPT [--state-in S] [--saves DIR] [--timeout S]

Without `--lua` the host plays the route and writes the PNG shots and savestates itself (the translate-retro-game
skill's `mesen_lib.lua` driver, frame for frame); with `--lua` the script drives the run through Mesen's Lua API.
In headless mode (`Emulator::SetHeadless`) the caller's thread runs each frame and the core skips:

- the emulation, video decode and render threads (each frame's hand-off to the decoder busy-waits),
- audio mixing and resampling, the frame limiter (even a zero wait slept to the next timer tick), rewind, auto-save,
- the debugger, unless a Lua script loads; then it runs scripts-only: Lua callbacks without access counters, CDL,
  event viewer, breakpoints, PPU cycle hooks or per-instruction call stack/disassembly.

Same frames as `Mesen.exe --testRunner` with the skill's settings: shots and probe logs compared byte-identical on
a SNES and a GBA game (thousands of mashed frames; a route from a savestate; native and Lua drivers; textcover and
watch probes). SNES savestates match byte for byte. GBA states are saved at the frame boundary, where Lua saved at the
next executed instruction (after a VBlank halt): play continued from either gives the same frames.

Benchmark (Ryzen 7 5800H, tybo.sfc, 6000 frames with `--mash 30`, through the skill's `emu.py`; `Headless/bench.py`
measures wall time, CPU time and peak RAM of the whole process tree, Python included):

| run | Mesen.exe --testRunner | mesen-headless |
|---|---|---|
| 1 run | 30.2 s, 29.9 CPU s, 101 MB | 19.3 s, 18.3 CPU s, 29 MB |
| 1 run, shot every 30 frames | 32.5 s, 28.9 CPU s, 105 MB | 18.8 s, 18.5 CPU s, 30 MB |
| 8 runs in parallel, shots | 52.0 s, 348 CPU s, 831 MB | 26.4 s, 204 CPU s, 237 MB |
| Lua probe, no-op script | 29.0 s, 28.6 CPU s, 102 MB | 20.4 s, 20.0 CPU s, 40 MB |
| Lua probe, textcover on a hot range | 32.7 s, 32.4 CPU s, 102 MB | 27.2 s, 26.4 CPU s, 40 MB |
| GBA (Bouken-Ou Beet), 4000 frames, shots | 25.9 s, 24.8 CPU s, 169 MB | 15.5 s, 15.1 CPU s, 58 MB |

The host alone peaks at 11 MB. Build (Windows x64): core libs, then the host:

    msbuild Mesen.sln -t:Core -t:Lua -t:SevenZip -t:Utilities -p:Configuration=Release -p:Platform=x64
    cargo build --release --manifest-path Headless/Cargo.toml

CI copies it into the Windows artifact beside Mesen.exe. Not yet built for Linux or macOS (`build.rs` links the
MSVC libs); there the skill falls back to `Mesen.exe --testRunner`.

## Build

Same as upstream (see COMPILING.md). The upstream `Build Mesen` workflow runs on every push to this fork; releases
(`qa-N`) repackage its artifacts under upstream's asset names (`Mesen_qa-N_Windows.zip`, ...).

CI difference: `.github/actions/get-librashader-action` downloads librashader from this fork's `librashader` release
instead of SourMesen/librashader's CI artifacts via nightly.link, which expired after that repo's last build
(2026-09-05). The release holds the libs from the qa-1 builds. Revert to upstream's URL once SourMesen rebuilds.

License: GPL-3.0, as upstream.
