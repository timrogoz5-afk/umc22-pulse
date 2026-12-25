<p align="center">🌐 &nbsp; English &nbsp; · &nbsp; <a href="technical.ru.md"><strong>Переключить на русский →</strong></a></p>

# How UMC22 Pulse 4.0 works

[Overview](../README.md) · [Changelog](../CHANGELOG.md)

Pulse exposes two outputs to the ASIO host and two inputs when capture is enabled. The host uses 32-bit floating-point samples. The DAW can request 48,000 Hz (default) or 44,100 Hz subject to a device probe. Stop streaming before changing rates. Pulse performs no resampling.

## Connecting to the interface

**BEHRINGER ASIO.** At startup, Pulse tries to open the manufacturer's driver for any of the five buffer sizes. The driver must run at the project rate, deliver 32-bit integer samples and use a packet size of at most `max(256, N)`, where `N` is the selected Pulse block size. Pulse allows 250 ms for warm-up after the first packet.

The manufacturer's driver callback only transfers samples. The Pulse thread assembles an input block and calls the host. For `N ≥ 512`, Pulse allows two block periods to process the mix. At 1024 samples, that works out to about 42.7 ms. For recording with software monitoring, start with 128 or 256 samples.

<a id="wasapi"></a>

### WASAPI shared

In a source build, set DWORD `WindowsAudio` to 1 under `HKCU\Software\UMC22 Pulse` to skip Behringer ASIO. Delete the value to restore automatic selection. Restart the host. This setting does not replace the Windows USB driver.

Pulse pairs active endpoints with USB containers for `VID_08BB&PID_2902`. Capture and playback must belong to the same card. Ambiguous matches fail. Other products with the same chipset may share this ID.

The Windows mix format must be stereo float32 at the project rate. For 128 and 256 sample blocks Pulse requests a short IAudioClient3 period starting at 3 ms, falling back to regular shared mode if unavailable. Actual latency depends on the device and queue depths.

With multiple cards, choose **WASAPI card** in the panel. Pulse saves the USB Container ID as `ContainerId` alongside the profile. A manual selection skips native ASIO. Re-select the card if changing ports changes its ID. **Automatic** restores normal startup order. Playback alone needs no capture endpoint.

The render target stays fixed from warm-up to stop. Block timestamps use the device clock and absolute frame count. **Slow blocks** includes input preparation, the DAW callback and output processing. Profile bit `0x10` bypasses the limiter and removes its delay. Lower playback volume before enabling bypass.

<a id="counters"></a>

## Reading the control panel

The panel refreshes four times per second while the driver is running. The counters reset each time the stream starts.

| Field | Meaning | What to check |
| --- | --- | --- |
| **In / Out** | Input and output latency reported to the host | Check the timing of a short take against your project. |
| **Empty** | The queue had too little data for the next output packet | Check the buffer size and plugin load. |
| **Gaps** | Data loss or a break in the input stream | Check the queue status in `MicCheck.cmd`. |
| **Slow blocks** | Processing a block took longer than one period | Check individual effects and instruments in the project. |
| **I/O errors** | An error occurred while starting or running the audio stream | Check USB connectivity, device access and the project rate. |

The 3.5 test notes document four runs of `Check.exe small-inputs` with 48-sample Behringer packets. At a buffer size of 128 samples, the driver reported 224 samples of input latency and 617 samples of output latency. At 256, it reported 352 and 681 samples, respectively. All four runs completed without dropouts or errors. These estimates apply to one configuration. The tests did not measure actual round-trip latency through an analog loopback.

## Building

Install stable Rust with the `x86_64-pc-windows-msvc` target, Visual Studio Build Tools with MSVC x64 and the Windows SDK. Cargo builds the project and the Windows SDK compiles the panel resources. The first build requires access to crates.io.

```powershell
cargo fmt --check
.\build.cmd
```

To build a previous version in a separate directory, run `git worktree add --detach ..\umc22-pulse-3.5 v3.5` and then run `build.cmd` in that directory. To install it, close FL Studio and run the corresponding `Install.cmd` as administrator.

## Analog loopback measurement

Enable inputs, close the DAW, disconnect speakers and headphones, switch off phantom power and Direct Monitor, and turn down gain and volume. Connect the left line output to line input 1. Only then run `.\Loopback.exe --analog`. It emits five short test bursts peaking near −30 dBFS without software monitoring. Append `44100` for 44.1 kHz. Check and MicTest accept the same trailing argument.

For each available backend and buffer size, the utility finds the peak normalized correlation and prints the median delay, reported In + Out, signed error (measured minus reported), range and individual delays in frames. Exclusive mode runs only at 128 and 256. Dropouts and weak matches invalidate the measurement. Check remains silent.

## Diagnostics

Run these checks from the extracted package or build directory. Before running tests that use the interface, close FL Studio and any other applications using it.

| Command | What it checks | Interface access |
| --- | --- | --- |
| `.\ResetTest.exe` | Apply, cancel, buffer size and input changes in a test host with a separate profile | None |
| `.\QueueTest.exe` | Input and output samples for 20 combinations of block and packet sizes | None |
| `.\MicTest.exe local list` | Channels exposed by the DLL in the current directory. Enable inputs first. | None |
| `.\Test.cmd` | Silent playback at all five buffer sizes | Output |
| `.\MicCheck.cmd` | Peak levels over five seconds using the local DLL | Input and output |
| `.\MicTest.exe installed` | The same peak levels using the DLL in `C:\Program Files\UMC22 Pulse` | Input and output |
| `.\Check.exe small-inputs` | Two four-second runs each at 128 and 256 samples, with a simulated load of 30% of one period | Input and output |

`QueueTest.exe` simulates processing time without accessing the audio interface. For blocks of 512 samples or more, every eighth call takes 175% of a period in the simulation. The rest take 75%. The test compares every sample with a reference value. The microphone utilities neither save nor play back captured audio.

## Source files

- [lib.rs](../src/lib.rs) and [asio.rs](../src/asio.rs) define the ASIO interface, COM factory and session management.
- [engine.rs](../src/engine.rs) manages the stream, double buffering and the limiter with 96 samples of lookahead at 48 kHz or 88 at 44.1 kHz.
- [native.rs](../src/native.rs) handles direct ASIO and USB queues. [wasapi.rs](../src/wasapi.rs) handles the fallback mode.
- [panel.rs](../src/panel.rs), [panel.h](../panel.h) and [panel.rc](../panel.rc) define the panel's behavior and appearance.
- The [utilities](../src/bin), [queue model](../src/queue.rs) and [ASIO simulator](../src/mock.rs) test the DLL and engine.

Pulse stores the profile under `HKCU\Software\UMC22 Pulse` as a DWORD named `Profile`. The lowest three bits encode an index from 0 to 4. The buffer size is `128 << index`. Bit `0x8` enables both inputs. The default value of 10 selects 512 samples and enables both inputs.
