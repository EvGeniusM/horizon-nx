# Switch builds and renderers

The Switch build is an NRO of `horizon-client` for `aarch64-nintendo-horizon`, built in
[bevy-horizon](https://github.com/JohnUzoka/bevy-horizon)'s toolchain container. It draws through one
of two GPU drivers, picked when it is built:

| Renderer | Feature | Driver | Status |
| --- | --- | --- | --- |
| Vulkan | `horizon-nx/vulkan` | NVK (Mesa's Vulkan driver for NVIDIA), `libvulkan_bh.a` | the released renderer, the default |
| deko3d | `deko3d` | deko3d, the console's own GPU API, through `third_party/wgpu_deko3d` | built from the `deko3d` branch; not released |

Loading and testing on the console: [Native client](native-client.md#switch-loading-and-hardware-tests).
Updates and releases: [Switch updates](switch-updates.md). Controls: [Controllers](controllers.md#nintendo-switch).
The deko3d backend's design (shaders, memory, submission, barriers, multi-draws, the shader cache, its
limits and tests) is in bevy-horizon's
[docs/deko3d.md](https://github.com/JohnUzoka/bevy-horizon/blob/deko3d/docs/deko3d.md); this page covers
what Horizon does with it.

## Building an NRO

For the NX wrapper use [the WSL build instructions](nx/DEVELOPMENT.md#сборка-в-wsl).
For the direct commands below, work in a disposable source archive, set
`HORIZON_GAME_BUILD_ID` to its commit and copy `packaging/switch/Cargo.switch.lock`
to `Cargo.lock` there. Keep the host checkout's lockfile intact.

```sh
sh packaging/switch/build.sh            # Vulkan on NVK
sh packaging/switch/build.sh deko3d     # deko3d
sh packaging/switch/build.sh deko3d /tmp/horizon.nro
```

The NRO goes to `target/aarch64-nintendo-horizon/release/horizon-<renderer>.nro` unless a path is
given. The script's header lists every setting; the ones a first build needs:

- `HX_BEVY_HORIZON`: a bevy-horizon checkout (target spec, `.cargo/config.toml`, crate patches). By
  default it is cloned to `~/.cache/horizon-switch/bevy-horizon` at the revision the build is written against.
- `HX_IMAGE`: the toolchain image, `horizon-switch-toolchain:local` by default. Build it once from that
  checkout's Containerfile: `docker build -f Containerfile -t horizon-switch-toolchain:local ~/.cache/horizon-switch/bevy-horizon`.
- Crate patches: vendored in `third_party/patches` and configured by `packaging/switch/horizon-patches.toml`.
- Vulkan: `HX_NVK_LIB`, the folder holding NVK's `libvulkan_bh.a` (required).
- deko3d: `HX_DEKO3D_LIB`, the folder bevy-horizon's `scripts/build_uam.sh` fills (required). Run that script once in the bevy-horizon checkout: it builds UAM
  v1.1.0 (deko3d's shader compiler) as `libuam.a` and deko3d v0.5.0 with bevy-horizon's patches as
  `libdeko3d_bh.a` and `libdeko3dd_bh.a` (the validating debug library), and records the tags and
  patches in `deko3d/BUILD_INFO`. The script stops if `libuam.a` is missing. NVK isn't needed.

`BEVY_HORIZON_DEKO3D_DEBUG=1` links the debug library, which also reports API misuse to the log
below. `HX_JOBS` (default 2) sets cargo's parallel jobs; each rustc on the client takes gigabytes of
RAM.

`third_party/wgpu_deko3d` is generated: bevy-horizon's `scripts/vendor_deko3d.sh <horizon checkout>`
replaces the folder from its `crates/wgpu_deko3d`, and the folder's `README.md` names the commit it
came from. Change the backend in bevy-horizon and copy it again rather than editing the copy.
Licenses of everything a deko3d build links: [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md#wgpu_deko3d).

## Shutdown and return to the launcher

Startup/resource-loading owners cancel and join abandoned work, and the renderer logger drains
and joins its writer before normal application exit. The native runtime then closes admission
for new threads and allows detached workers a short grace period to finish. A returned worker
closure is not sufficient: its native thread must have terminated and its stack/handle closed.

If any native lifetime remains, or its accounting is uncertain, Horizon invokes libnx's
whole-application AM exit protocol **before** release hooks or filesystem teardown. This can
return to HOME rather than the launcher that started Horizon. Returning to the homebrew loader
or relaunching another NRO is allowed only after workers are closed and the heap is safe to reuse.
Selecting an eventual AM-exit flag alone is insufficient: libnx's normal exit sequence would
still unmount filesystems before reaching `appletExit`.

## What differs on deko3d

- **One driver per NRO.** `deko3d` (on `horizon-game`, `horizon-client` and `horizon-nx`) can't be
  built with `horizon-nx/vulkan` or `nx-allocator`, which needs NVK's top-down memory region: the
  build stops with a `compile_error!` (`crates/horizon-nx/src/lib.rs`). NVK isn't linked.
- **The backend is reported as `Noop`.** wgpu has no name for a backend outside it, so the adapter's
  backend is `Noop`, and a benchmark report's `hardware.gpu` reads `"backend": "noop"`, name
  `Nintendo Switch Tegra X1 (deko3d)`. The device is made from `wgpu_deko3d::instance()`
  (`gfx/device.rs`), whatever the Graphics API setting says; errors at the renderer's start name it
  deko3d.
- **GPU Culling is unavailable.** It needs count draws (`MULTI_DRAW_INDIRECT_COUNT`), which the
  backend doesn't offer, so the render thread's walk decides what is drawn (`gpu_culling::supported`).
- **Frame Generation is unavailable.** Video Settings doesn't offer it on the Switch, and a saved
  `frameGeneration:fsr3.1` reads as off (`FrameGeneration::AVAILABLE`). Measured on deko3d (rc033,
  no pack, 1280x720): `FG optical flow` 77.8 ms and `FG interpolation` 73.2 ms a frame, so the game
  drew about 6 real frames a second; under NVK its passes cost 70-82 ms. The 0.3.0 abort with it on
  was its compute passes needing more scratch than the queue had (0x1a00 bytes a warp against
  deko3d's default 2 KiB), fixed in the backend (16 KiB a warp, `bridge.c` `dkp_open`).
  - Its code keeps the deko3d work from 2026-11-30, for when its passes get cheap enough: it frees
    its video memory (~100 MB at 1280x720) while off or under a shader pack and turns itself off
    when there's no room; `HORIZON_GPU_PASSES=on` times `FG motion`, `FG optical flow`,
    `FG interpolation` and `FG copy`; its clears are a pass and the last frame's world is a second
    target (no copy-engine work between its passes, as recomp-nx found for FSR 3.1 on deko3d);
    `HORIZON_FRAMEGEN_PACING=fifo|sleep` picks and logs the real frame's pacing.
- **A GPU memory block that doesn't fit is an error, not an abort.** deko3d's release library aborts
  the process when a memory block can't be allocated (LIBNX ABORT 2359-0003: module 359,
  `DkResult_OutOfMemory`), so the backend allocates each block's memory itself and reports a
  failure as out of memory (`native/bridge.c`'s `make_memory`). Where the renderer has a fallback,
  as on Vulkan (#13624: a terrain page, a frame target), it does without what didn't fit; elsewhere
  wgpu's error handler stops the game with the allocation's name in the log.
- **Occlusion culling runs.** UAM compiles the shaders' `layout(early_fragment_tests)` and deko3d
  forces the early depth test for them, so the test runs as on Vulkan (`gfx/cull.rs`). In the forest
  benchmark below it saves 2.4 ms of GPU time per frame where terrain is hidden and costs about 1 ms
  over the whole flight.
- **Shaders compile on the console.** The backend translates WGSL to GLSL with naga and compiles it
  with UAM the first time a shader is used, then keeps the program in `sdmc:/.deko3d/shader_cache`
  (one folder per UAM build), as NVK keeps its programs in `sdmc:/.mesa`. The first launch is
  slower; deleting the folder clears the cache. The GLSL writer's depth-texture change for this is in
  `third_party/naga` ([THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md#naga)).
  UAM 1.1.0 compiles a `main` that ends in `if (c) { discard; } else { return; }` (naga's GLSL of a
  void fragment entry ending in `if c { discard; }`) without an EXIT: the discarding invocations
  never finish and the queue times out. The backend ends such bodies with one `return` of their
  own (`shader.rs`'s `end_with_return`); it was what lost the device with Daybreak's shadows.
- **GPU faults are logged.** deko3d's fatal errors and warnings (a GPU fault's details, a failed
  submission) go to `sdmc:/switch/deko3d.log`, where upstream's release library aborts without a
  word; the debug library adds misuse reports there.
- **Copies out of an array layer start at that layer.** deko3d 0.5.0's `dkCmdBufCopyImage` reads
  the source from layer 0 whatever layer the copy names, so every layer copied out of an array
  came from layer 0. Classic (`shaders/`) packs, whose terrain draws per section here (deko3d's
  128 MiB storage bindings are under the flat draws' 256 MiB pages), get a block atlas copied from
  the sprite arrays one layer per cell: in 0.3.0 every block showed layer 0's sprite, tinted
  (horizon-nx#13). The bridge (`bridge.c`'s `dkp_copy_image`) now starts the source view at the
  layer. A copy from a 3D slice past 0 still reads slice 0; Horizon copies 3D images whole.
  `HORIZON_PACK_ATLAS_DUMP=1` in `env.txt` writes each shader pack block atlas made to the game
  folder as `pack_atlas.png`, with the table terrain reads it by as `pack_atlas.txt` (one line
  per sprite layer: its corner and side in atlas pixels); `HORIZON_PACK_ATLAS=grid` gives flat
  draws, where a device has them, the same grid instead of the stitched atlas.
- **Shader packs: command memory and early depth.** wgpu-core gives each render pass its own
  backend command buffers, so a classic pack's frame records about 50 of them, each holding a
  64 KiB command chunk until its fence. With 64 chunks pooled, 0.3.1 made and destroyed 7.5 chunks
  a frame with RAY_TRACING_POTATO (5-8 ms of `block_create` and `block_destroy` per frame in
  `deko3d::timing`); the bridge now keeps up to 256 (16 MiB), `WGPU_DEKO3D_CHUNK_POOL=N` in
  `env.txt` sets another limit. A pack drawing terrain with `gbuffers_terrain` alone (both
  parts in one pass, each quad with its part's alpha test) draws the opaque quads, listed apart
  as Horizon's own terrain is here, through a variant of the program without the cutout test, so
  they keep the early depth test the `discard` costs the rest (`HORIZON_SHADER_PACK_WITHOUT=opaque-split`
  turns it off; `HORIZON_TERRAIN_AB=0,4` alternates it with one pass in a run).
  `HORIZON_GPU_PASSES=on` (or `detail`) times the GPU passes from the start, as
  `horizon-ctl gpu-passes` does, and logs the medians of Horizon's and the pack's every 300 frames.
- **Shader packs: occlusion culling.** Where a pack draws the terrain, Horizon's own terrain draw
  (whose depth the world pass's occlusion test reads) is skipped, so until now every section in
  the frustum drew (about 1,360 draws and 390k triangles facing a forest with RAY_TRACING_POTATO,
  against some 8k triangles drawn by vanilla's culled frame). Now the pack's terrain pass draws
  the sections the last test saw, the boxes of the rest are drawn in a depth-only pass against
  the pack's own depth (in its matrices, GL's layout, grown by two pixels for a pack's jitter),
  and the pass draws again the sections they found in sight. The picture is the same: a section
  is left out only where every fragment of its box, a block larger than its geometry, fails the
  depth test the pack's terrain makes. Packs whose terrain programs bind images or storage
  buffers (which take writes from hidden fragments) draw all of it, as do flat draws (desktop);
  the log says which at the first pack frame (`shader pack terrain: culled by occlusion` or
  `not culled by occlusion (why)`). **Off unless `HORIZON_SHADER_PACK_WITH=occlusion`:** on the
  console (rc032, RAY_TRACING_POTATO) it culled every opaque section ("sections 0k", the ground
  drawn as sky), so it stays opt-in until that is fixed. `HORIZON_SHADER_PACK_WITH=blit-load`
  likewise opts in to the pack blit loading instead of clearing on deko3d (untested on its own).
- **Fifo only.** Both renderers present with Fifo. Mailbox (swap interval 0) was tried on deko3d:
  25.7 FPS over 2 runs against Fifo's 26.0, with a one-second hitch in one run.
- **At most two frames on the GPU.** Before acquiring the next image, `dkp_acquire` waits for the
  present two back to finish on the GPU, so the CPU prepares one frame while the GPU draws the
  other. Until 0.3.2 the render thread ran ahead until the ring was full (~4.6 frames with a shader
  pack), so input waited behind every queued frame: at 30 fps that felt far laggier than NVK. 0.3.3
  waited for the previous present (1): the CPU and GPU took turns, so a GPU frame past ~13 ms
  missed the refresh (looking over water on a Switch Lite: 30 fps with 1, 40 with 2, controls
  feeling the same). `WGPU_DEKO3D_FRAME_LATENCY=n` in `env.txt` sets it (1: as 0.3.3; 0: no limit,
  as 0.3.2); the bridge's timings show the wait as `frame_wait`.

## Performance against NVK

Horizon's own benchmark (`--benchmark forest`, [Benchmark your own machine](benchmark.md#benchmark-your-own-machine)),
render distance 12, 1280x720, stock clocks, the 12-second forest flight, on one console. "Before" is
deko3d without the changes in the next table; "0.3.0" has them.

| | NVK, packed terrain vertices (3 runs) | NVK, wide terrain vertices (1) | Build 40, NVK (1) | deko3d before (2) | deko3d, 0.3.0 (2) |
| --- | --- | --- | --- | --- | --- |
| avg FPS | 24.4 | 36.9 | 42.2 | 21.2 | 47.2, 50.3 |
| 1% low FPS | 14.3 | 23.3 | 24.4 | 11.6 | 32.7, 32.9 |
| p50 / p99 frame ms | 35.8 / 69.5 | 24.2 / 42.7 | 20.1 / 40.2 | 49.6 / 83.2 | 17.6 / 29.5 |
| CPU p50 ms | 7.1 | 6.3 | 5.2 | 31.1 | 4.7 |
| GPU p50 ms | 34.2 | 23.0 | 16.4 | 32.4 | 15.5 |

"deko3d, 0.3.0" is the release candidate (`release/switch-0.3.0`, rc3): nearest texels (the Switch
default), the terrain pipelines built for their options, and the fade check's derivatives skipped
for quads that aren't fading (9e0d3387af: 43.6 → 48.7 fps over the build before it, 2 runs each).

Packed terrain vertices cost NVK about 11 ms of median GPU and make no difference on deko3d (25.6
FPS with wide ones). The Switch now defaults to the wide ones (0.2.0's choice for NVK);
`HORIZON_PACKED_QUADS=1` turns packed ones on. The table's runs above used packed ones.

### Solid terrain against Build 40

The gap to Build 40 is the terrain shader's code, not deko3d: Build 40's solid fragment and vertex
shader (adapted to today's bindings, today's vertex pulling kept) run on deko3d at GPU p50 15.2 and
16.3 ms (2 runs, 42.0 and 46.2 FPS) with `HORIZON_NEAREST_TEXELS=1`, against 25.7 ms for today's
shader in the same build. That build replaced terrain.wgsl from a file on the SD card, a
measurement harness that isn't in the branch.

Most of it was registers. A shader on the Switch's GM20B gets the registers of its largest path,
taken or not, and above 32 fewer warps run at once. UAM 1.1.0's counts (registers / static
instructions) of the solid fragment shaders, with no texture filtering:

| Solid fragment shader | `fs_opaque` | `fs_solid` |
| --- | --- | --- |
| Texture Filtering and emissive overlays read per frame (before) | 35 / 792 | 38 / 954 |
| Built for the Texture Filtering option | 20 / 306 | 20 / 456 |
| ... and without emissive overlays (now, default resources) | 17 / 150 | 17 / 300 |
| now, `HORIZON_NEAREST_TEXELS=1` | 9 / 90 | 13 / 240 |
| Build 40 | 6 / 60 | 13 / 210 |

RGSS's four taps set the register count of every pipeline while the option was read per frame,
and the emissive overlays' second sprite path doubled the code. Both are now pipeline constants
(terrain.wgsl's `TEXTURE_FILTERING` and `EMISSIVE_OVERLAYS`, gfx.rs's `TerrainBuild`): changing
Texture Filtering, or a frame with emissive overlays (OptiFine-style packs, native mods) in a
renderer built without them, has the game make the renderer again, as 4x MSAA does. Split-screen's
renderers aren't made again, so they keep reading both per frame. The image doesn't change.

The other options' pipelines run too: RGSS (Texture Filtering 1) at GPU p50 47.5 and 46.1 ms
against 50.1 ms before (one run), anisotropic (2) at 26.5 ms (one run). RGSS's four taps keep it
the slowest option on the Switch, with or without this change: its 1% low was 1.7–5.3 FPS on both
builds.

RGSS then took four taps in a loop that UAM kept a loop (`BGNLOOP` in its TGSI), one texture
fetch per pass: 32 registers in `fs_opaque`, against 17 for anisotropic. At a lake and forest
view (Switch Lite, 1280x720, mipmaps 2, render distance 12) its "World" and "World after culling"
passes took 58.7 + 41.0 ms against None's 16.6 + 6.6. RGSS now takes vanilla's four taps at
vanilla's level, written out (terrain.wgsl's `rgss_taps`): 30 registers and no loop in UAM's
build of `fs_opaque`. Two taps half a pixel apart along the longer gradient, tried first (rc038),
brought the world passes there to at most about 26 ms but still looked grainy, so RGSS samples
as vanilla does.

Forest benchmark, GPU p50 (two runs each; builds of the `deko3d` branch from the same day; the last
row's also has the GLSL loop fix of `third_party/naga`, about 0.5 ms):

| Build | default | `HORIZON_NEAREST_TEXELS=1` |
| --- | --- | --- |
| before | 30.1 ms, 28.9 FPS | 26.0 ms, 34.0 FPS |
| Texture Filtering as a pipeline constant | 26.7 ms (27.5, 26.0) | – |
| ... and emissive overlays too (now) | 24.2 ms (24.3, 24.2), 35.7 FPS | 20.2 ms (20.1, 20.3), 41.3 FPS |

Build 40 on NVK flies the same benchmark at 16.4 ms, 42.2 FPS; with Build 40's shader the deko3d
build above was at 15.7 (`HORIZON_NEAREST_TEXELS=1`). Between 20.2 and 15.7 ms the two shaders
still differ in the sprite sampled at the UV's gradients (`textureSampleGrad`, which keeps distant
tiles' mip level across block seams) where Build 40 took implicit ones, the chunk fade-in's mix
toward the fog colour, and today's wider vertex output. Without the fade-in's mix (the harness
build, one run) it was 19.3 against 20.2 ms; the mix is vanilla's visible fade-in, so it stays.

Tried without gain: moving the vertex shader's colored-light loop first (39 → 32 registers in the
section vertex shaders; 30.4 ms in one run against 30.1) and, earlier, a minimal vertex shader.

**Nearest texels are the Switch's default** (Texture Filtering 0, the default option): the sampler
takes the nearest texel, with no snapping in the shader, and mips stay blended, as Build 40 does.
Up close texel edges are sharper than `sample_nearest`'s; the image is otherwise the same.
`HORIZON_NEAREST_TEXELS=0` (in `env.txt`) turns it off on the Switch, `=1` turns it on elsewhere.
The other Texture Filtering options sample as before.

With it, a face inside one sprite samples at the sampler's implicit level, and a face whose sprite
repeats once a block (a far tile's, a section's merged face; a flat bit beside the layer tells
them apart) at the level its unwrapped gradients give (`textureSampleLevel`), where every face
took `textureSampleGrad` before. `TerrainWire` also carries 16 components instead of 20 (an
unused pair dropped, `emission` packed above the 16-bit layer). The forest benchmark, nearest
texels, measured on one day through the harness build (terrain.wgsl from the SD card; not in
the branch). UAM counts with no texture filtering and no emissive overlays:

| terrain.wgsl | runs | GPU p50 ms | avg FPS | `fs_opaque` | `fs_solid` | section vertex |
| --- | --- | --- | --- | --- | --- | --- |
| `textureSampleGrad` (before) | 2 | 16.7, 18.6 | 39.4, 41.1 | 9 / 90 | 13 / 240 | 38 / 654 |
| every face at its gradients' level | 1 | 20.6 | 40.3 | 9 / 102 | 13 / 252 | 38 / 654 |
| ... and 16 components | 1 | 20.5 | 40.9 | 10 / 102 | 14 / 252 | 37 / 654 |
| ... without the colored-light loop (measurement only) | 1 | 20.6 | 41.4 | 10 / 102 | 14 / 252 | 29 / 594 |
| implicit level inside one sprite (now) | 2 | 18.4, 16.2 | 43.7, 42.4 | 10 / 114 | 15 / 270 | 38 / 666 |

GPU p50 moved by up to 2 ms between runs of the same shader that day, so only the frame rate
separates these: implicit sampling gained about 2.7 FPS over `textureSampleGrad`, while the level
at the gradients, the narrower output and 8 fewer vertex registers didn't help (one run each).
The full builds, nearest texels: this branch 18.5 ms, 42.8 FPS (one run); the build before it 20.8
ms, 34.8 FPS the same day (one run, with a hitch: 1% low 3.1 FPS) and 20.2 ms, 41.3 FPS over two
runs the day before.

What moved deko3d from "before" to "now", as measured on the console:

| Change | Effect |
| --- | --- |
| Indirect multi-draws as one macro call | gpfifo entries per submission ~580 → 26; CPU 32 → 6.4 ms |
| Submission doesn't wait for the GPU (a backlog instead) | the CPU no longer waits for the previous frame |
| Barriers only for real hazards | full barriers ~43 → 9 per frame |
| Occlusion culling on deko3d | −2.4 ms GPU where terrain is hidden; about +1 ms in this flight |
| Queue command memory 64 KiB → 1 MiB | `dkQueueSubmitCommands` 16–30 → 0.01 ms per frame; 1% low 6.2 → 16.1 FPS, p99 116.5 → 60 ms |
| Solid terrain in two passes (opaque, then cutout with `discard`) and sprites sampled at an explicit level | GPU 33.7 → 30.1 ms; 25.7 → 28.9 FPS |
| Solid terrain built for the Texture Filtering option and the emissive overlays in use ([above](#solid-terrain-against-build-40)) | GPU 30.1 → 24.2 ms; 28.9 → 35.7 FPS |

Tried without gain: hardware compression of colour targets (`DkImageFlags_HwCompression`: GPU 36.3
against 35.9 ms) and Mailbox (above).

Both renderers are GPU-bound here. With Fifo a frame takes 33.4 or 50 ms (two or three refreshes),
so small GPU savings show in the FPS only when they move frames across that line. By Resolution
Scale (deko3d before the two terrain passes, one run each except 100%):

| Resolution Scale | GPU p50 ms | avg FPS |
| --- | --- | --- |
| 100% | 33.8 | 25.7 |
| 75% | 27.7 | 31.7 |
| 50% | 20.7 | 39.0 |

A straight-line fit gives about 17 ms that scales with the pixel count and 16 ms that doesn't
(geometry and culling); that split is an inference from three points. Other Switch ports on deko3d
(sa2-nx, nfsmw-nx) were about twice as fast as on NVK because they were CPU-bound (PM4 emulation and
NVK's cost per draw); Horizon's CPU time was already below its GPU time on NVK.

To run it on the console, put an `args.txt` beside the NRO (its lines are added to the command line):

```text
--resources ../horizon/resources --render-distance 12 --benchmark forest --name Player15839
```

and an empty `env.txt` (stock clocks, no CPU boost). The fixed `--name` gives every build the same
offline player and skin. The game creates `horizon-benchmark`, flies the scene, writes
`benchmarks/game-<time>-forest.json` beside the NRO and quits. The table's rows are the report's
`frames[0]` fields `avg_fps`, `low_1pct_fps`, `p50_ms`, `p99_ms`, `cpu_p50_ms` and `gpu_p50_ms`
([Benchmark report format](benchmark-report.md)). Compare reports from the same render distance,
handheld or docked mode and clocks.

## Input and loading fixes

Found while measuring input lag on deko3d; they apply to both renderers.

- Pad taps shorter than a frame register: [Controllers](controllers.md#nintendo-switch).
- Menu blur (behind Create World and Options) runs at half size on the Switch: the six full-size
  passes cost 37–107 ms of GPU at 1280x720 (7–11 FPS on deko3d, 8–9 on NVK); at half size Create
  World runs at 20–22 FPS on deko3d.
- The game reads version 3 of `resources/horizon-data.bin`, which the 0.2.x Switch release writes.
  Reading only version 2, it opened about 23,000 files one at a time (core tables 62–101 s instead
  of about 7 s) and then rewrote the shared file as version 2, which the release rejects. The rewrite
  now replaces only an unusable file and keeps 128 MiB of the card free.

## Frame drops while playing

`--benchmark travel` (render distance 12, the 32-second flight over new terrain, then four 4-second
holds), two runs per build; frames of 50 ms or more are hitches at Fifo's 16.7 ms:

| Build | travel avg FPS | 1% low FPS | max frame ms | frames ≥ 100 ms | threads created per 10 s |
| --- | --- | --- | --- | --- | --- |
| before | 48.0, 55.2 | 3.1, 15.7 | 2542, 458 | 4, 2 | 11.8, 11.7 |
| `[Thread]` lines queued | 58.4, 56.6 | 39.8, 31.0 | 37.5, 37.1 | 0, 0 | 12.4, 11.9 |
| ... and one audio device thread | 56.6, 56.6 | 31.2, 31.0 | 32.7, 36.2 | 0, 0 | 2.5, 2.3 |
| ... and one freeing thread | 56.6, 58.3 | 31.2, 38.4 | 32.5, 40.5 | 0, 0 | 0.7, 0.7 |

The holds ran at 60 FPS in every build. The hitches were frames of 0.3–2.5 s whose timed steps added
up to a few ms, each with one thread created in it. horizon-nx wrote every thread's `[Thread]` line
to the SD card on the creating thread, behind the log writer's lock, which the writer holds while
it writes and syncs `log.txt` (a sync can take a second). The lines now go through the writer's
queue. The threads came from the render thread: the audio output's device check started one every
second (as `SoundEngine` looks at the devices), and freed buffers and unloaded chunk columns got one
per batch. Each now has one long-lived thread.

`HORIZON_SPIKE_LOG=MS` (in `env.txt`) logs each frame of `MS` or more with its timed steps, the
threads created in it and the uploads waiting, and every 10 s a count of slow frames; each
`[Thread]` line names its creator's return addresses (NRO offsets, `nm` of the ELF names them).
What it still shows in this benchmark: the section arena growing a page (`arena_grow`, 63–65 ms
on the render thread, about once a run) and frames waiting up to 90 ms for the GPU. Pausing (which
saves) gave one frame of 135 ms before and 70 ms after the queued lines (one session each).

## World loading

`--benchmark forest` (render distance 12, seed 1234), two runs per row, on the bench's settings
(Battery Mode, automatic workers: 1 while playing) and on 3 workers without Battery Mode. Every
row ran with `HORIZON_NO_DATA_FILE=1` (`hx-bench-var.py` always sets it), which makes the world's
open slower than a player's (open → join about 130 s instead of about 22 s). "First frame" and
"spawn loaded" count from the process start; "forest" is the teleport's load.
The new rows are one build with the changes switched off or on by `env.txt` (`HORIZON_SPAWN_HOLD`,
`HORIZON_NX_WORLD_BOOST=0`); the bench's held row ran before the 120 s fix below, which only
matters without the hold. The default is the "FastLoad through the open" row: the hold is opt-in.

| Build (Battery Mode, 1 worker) | open → join s | first world frame s | spawn loaded s | forest s | chunks/s | flight FPS | 1% low |
| --- | --- | --- | --- | --- | --- | --- | --- |
| before | 127.8, 133.5 | 239.3, 232.7 | 285.3, 292.1 | 79.4, 78.2 | 8.0, 8.1 | 36.1, 37.7 | 24.0, 24.0 |
| all workers while loading | 132.1, 133.6 | 238.1, 233.4 | 273.5, 267.1 | 55.8, 53.2 | 11.4, 12.0 | 36.2, 36.4 | 23.9, 23.9 |
| ... and FastLoad through the open | 90.3, 90.1 | 197.0, 190.1 | 235.0, 228.7 | 51.7, 56.3 | 12.3, 11.3 | 36.3, 36.4 | 24.8, 23.7 |
| ... and the loading screen held until the spawn view is in | 90.3, 88.8 | 219.3, 207.1 | 227.8, 213.3 | 48.8, 48.8 | 13.0, 13.1 | 36.1, 36.2 | 23.8, 24.5 |
| ... with 3 workers while loading | 90.6, 88.5 | 212.4, 204.3 | 211.8, 212.9 | 51.0, 51.0 | 12.5, 12.5 | 36.2, 36.1 | 23.6, 24.0 |

| Build (3 workers, no Battery Mode) | open → join s | first world frame s | spawn loaded s | forest s | flight FPS | 1% low |
| --- | --- | --- | --- | --- | --- | --- |
| before | 132.8, 133.0 | 239.0, 232.0 | 268.0, 260.6 | 56.8, 44.5 | 29.5, 29.6 | 23.3, 23.5 |
| FastLoad through the open | 89.7, 86.6 | 194.3, 188.5 | 223.7, 217.0 | 56.7, 50.5 | 28.8, 29.4 | 23.4, 22.4 |
| ... and the loading screen held | 89.7, 88.3 | 233.3, 203.2 | 210.4, 208.2 | 34.3, 52.6 | 28.8, 28.2 | 23.4, 5.1 |

- **Workers.** The job pool starts its loading count (the automatic count without Battery Mode's
  halving, 2 on the Switch, or the player's own if higher) and runs only the playing count until
  a world loads: its open and loading screens, a teleport (more than 4 chunks in a frame) or a
  dimension change, until the view's outer columns are in and nothing is in flight for 1 s (at
  most 120 s after the last loading screen). Flight runs on the playing count, and its frame rate
  did not change. Two flights of the fourteen on the new builds had one long frame (952 ms and
  648 ms, 1% low 4.5 and 5.1 FPS: a workers-only run before the 120 s fix, not in the table, and
  the last row); the four before had none. Not attributed. `HORIZON_LOAD_JOB_THREADS=N` sets the
  loading count; 3 instead of 2 measured no faster.
- **FastLoad.** The benchmark's open (no loading screen is drawn while it waits) now asks for the
  boost: open → join 130 → 89 s. It ends when the world shows (at its first mesh), or with the
  loading screen held, once the spawn view is in.
- **Holding the loading screen** (`HORIZON_SPAWN_HOLD=1`, off by default) shows the world later
  than showing it at the first mesh (run for run: 22 and 17 s on the bench's settings, 39 and 15 s
  on 3 workers; the screen stays up 20–41 s after join instead of 2–3 s), with the spawn area loaded
  when it shows; the spawn area is in 7–15 s sooner. The hold's own test (outer columns in, nothing
  meshing) is stricter than the benchmark's: in two runs the benchmark counted the spawn loaded
  before the screen went away, and in one of those its teleport ran behind the held screen (the
  34.3 s forest).
- **Where open → join goes** (`HORIZON_STARTUP_TRACE`, one run before, unboosted): the world's
  preparation on its thread (`world.prepare`, 66.5 s, of which the worldgen data 11.9 s), then the
  server's `open_world` (51.6 s), then 4.1 s waiting for the recipe and registry preload (which ran
  beside them for 75 s; `sync.recipes.item_catalog` 5.4 s) and 2.1 s settling the spawn.
- **A generated chunk's stages** (the job log's new line, wall time on a worker, about 2,250 chunks
  a run): noise 18.6–19.3 ms, surface 10.5–10.9, carvers 5.4–5.5, structures 2.7–5.1, biomes
  2.8–3.1.

Workers while playing, on the final build (Battery Mode, `workers:N`, 3 workers while loading,
`HORIZON_SPIKE_LOG=100`), two runs each:

| Play workers | flight FPS | 1% low | GPU p50 ms | max frame ms | forest s |
| --- | --- | --- | --- | --- | --- |
| 1 (automatic: 2 while loading) | 36.5, 36.0 | 24.1, 24.0 | 24.0, 24.3 | 45.9, 46.1 | 50.8, 52.2 |
| 1 | 36.3, 37.1 | 23.8, 22.6 | 24.2, 23.7 | 46.9, 52.6 | 37.7, 41.8 |
| 2 | 30.1, 30.5 | 23.4, 22.6 | 30.6, 30.8 | 46.7, 47.6 | 39.6, 47.7 |
| 3 | 28.2, 28.6 | 23.2, 23.1 | 32.9, 31.9 | 45.8, 46.7 | 53.5, 41.5 |

A second play worker costs the flight about 6 FPS and a third about 2 more, and the GPU's frame
time rises with them (why is not measured); the 1% low stays near 23. One play worker is the
fastest flight, so the Switch's automatic count while playing is 1, with or without Battery Mode
(`Graphics::worker_threads`); loading still takes the automatic 2, and a `workers` setting above
0 sets the playing count, with loading taking the larger of it and 2. None of these eight flights had a frame over 53 ms, so the two long frames seen
earlier did not come back. Generation while flying (the job log's windows after the load) is too
coarse at 10 s to compare the counts. The load counts disagree: 3 workers while loading beat 2 here
(forest 37.7, 41.8 s against 50.8, 52.2 s), but not with the loading screen held (51.0 against
48.8 s, both runs); the console's battery was low from about the third row on.

With the player's data file (`hx-bench.py`, the integrated build of all the above as the baseline):
open → join 12.2, 12.4 s, first world frame 26.6, 26.9 s, spawn loaded 33.5–36.2 s after it,
forest 51.6, 60.4 s; a generated chunk's noise 19.5 ms and surface 11.0 ms of about 41 ms.

- **Density caches.** A chunk's reset dropped its cache cells, so every chunk allocated its cached
  volumes again; they now keep their buffers. Byte-identical (`chunkgen_bench` snapshots, 12 areas);
  noise 19.3, 19.2 ms against 19.5, 19.4, the forest 47.5, 52.0 s: within the runs' spread.
- **What is left in the noise** (host profile, seed 1234): Perlin volumes 9% of the generation
  thread, aquifers 5%, Perlin points 3%, interpolation 2.9%, the rest under 1.5% each. The column
  fill already reads a column as one slice, writes solid runs at once, skips the air above the
  aquifer and keeps its longest buffer.
- **Surface.** The rule is compiled once per worker already; one compiled rule per biome set
  (OPTIMIZATIONS.md) is not done. A chunk's nine biome-chunk clones and biome names are inside the
  host's 0.4–0.5 ms biome stage.
- **Light jobs** (the job log's counts, one forest run): 1,585 first lights and 1,110 relights, of
  which 34 changed any light. 1,054 of the columns queued for a relight came from
  `relight_beside_unlit` (an edit that changed a lit column's light beside an unlit one: fluids
  settling at the loading edge, every few ticks), 142 from edits on unlit columns; a neighbour's
  arrival relit 6. Light jobs took 17.5 s of worker time, the unchanged relights about 7 s of it.
  Relighting such a column at most every 2 s (later edits waiting for that one job) cut the
  relights to 652 and 658 and light's worker time to 14.4, 14.5 s, but the load did not get
  faster (world 62.9, 67.0 s; spawn 34.5, 39.4 s after the first frame; forest 51.6, 53.3 s), so it
  was reverted. The job log's light lines (first lights, relights by cause and outcome, the columns
  queued by where) stay: a few counters per light job.

## World names outside ASCII

The Switch's FS service can't hold a non-ASCII file name: it reads a path's bytes as Shift-JIS,
and its listings leave out every name that isn't ASCII. Up to 0.2.1 a world named `Мир` was saved
under a mangled folder name that no listing showed, so it never appeared in the world list.

horizon-nx replaces the SD card's newlib device with a copy (`crates/horizon-nx/src/sd_names.rs`,
ported from KoHaku743/horizon-nx's fix for its issue #7): each path part with a non-ASCII
character goes to the card as `xn--` and its Punycode (RFC 3492), so `saves/Мир` is
`saves/xn--o0a0dya` on the card, and listings turn that form back into `Мир`. ASCII paths go
through untouched. A folder an earlier build wrote under a raw name is still found by that name:
the first time the game asks for it (`--world Мир`, or a new world named the same, whose folder
search checks the name), it is renamed to its `xn--` form and lists from then on. A computer reading
the card sees the `xn--` names.

## Known issues

- On the title screen, GPU time per frame grew from 6–8 ms to 19–23 ms after minutes in the menus
  (seen on deko3d during the input-lag work, not investigated).
- The splitscreen pad reader and ZL/ZR (read as digital triggers) don't keep taps shorter than a
  frame yet.
- Whether deko3d's ZCULL (the hardware's coarse depth rejection) engages for Horizon's depth buffer
  is unmeasured.
- The effect of render distance and far-terrain detail on deko3d's GPU time is untested.
