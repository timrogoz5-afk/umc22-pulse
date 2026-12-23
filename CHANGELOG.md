<p align="center">🌐 &nbsp; English &nbsp; · &nbsp; <a href="docs/CHANGELOG.ru.md"><strong>Переключить на русский →</strong></a></p>

# Changelog

[Installation](README.md#getting-started) · [Diagnostics](docs/technical.md#diagnostics) · [Tags](https://github.com/timrogoz5-afk/umc22-pulse/tags)

## Unreleased

- A driver that hangs during startup no longer blocks the host. Start fails after about 6 seconds at most, and the device stays reserved until the stuck call returns.
- After a stream error the host can stop, recreate buffers and start again directly from the reset request.
- WASAPI shared reports an error if playback stalls for 2 seconds while capture keeps running.

## [4.0.0](https://github.com/timrogoz5-afk/umc22-pulse/releases/tag/v4.0)

- Rewrote the driver, control panel and diagnostic tools in Rust. Kept the same CLSID, driver name, settings format, five buffer sizes and two mono inputs.
- WASAPI now finds active devices by name without relying on IDs specific to one computer.
- Added a stream restart test using a simulated Behringer ASIO driver. Building with Cargo leaves the installed driver unchanged.

## [3.5](https://github.com/timrogoz5-afk/umc22-pulse/releases/tag/v3.5)

- Direct BEHRINGER ASIO now also supports buffers of 512, 1024 and 2048 samples.
- Larger buffers allow more time to process the mix and use larger queues in WASAPI shared mode.
- The updated ASIO panel shows the active audio mode, estimated latency and the number of blocks that took longer than one period to process.
- The new `QueueTest.exe` utility tests the queues without an audio interface.

## [3.4](https://github.com/timrogoz5-afk/umc22-pulse/tree/v3.4)

Added direct access to the manufacturer's ASIO driver for 128- and 256-sample buffers. If startup fails, Pulse tries WASAPI shared. The panel shows the active mode.

## [3.3](https://github.com/timrogoz5-afk/umc22-pulse/tree/v3.3)

Reduced the amount of audio queued at startup for WASAPI input with 128- and 256-sample buffers. Added the `small-inputs` test to `Check.exe`.

## [3.2](https://github.com/timrogoz5-afk/umc22-pulse/tree/v3.2)

WASAPI capture runs on a separate event. Features include two mono inputs, a stereo output with a limiter and a microphone level check that saves no audio to disk.

The source code for versions 3.2–3.4 comes from project backups. See [how to build an earlier version](docs/technical.md#building).
