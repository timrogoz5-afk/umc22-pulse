<p align="center">🌐 &nbsp; English &nbsp; · &nbsp; <a href="docs/README.ru.md"><strong>Переключить на русский →</strong></a></p>

<h1 align="center">
  <img src="docs/pulse.svg" alt="UMC22 Pulse — ASIO for Windows x64" width="100%">
</h1>

<p align="center"><strong>The first driver that really works for my Behringer UMC22.</strong></p>

<p align="center">
  <strong>4.0 · Rust · Windows x64</strong> ·
  <a href="https://github.com/timrogoz5-afk/umc22-pulse/releases/download/v4.0/UMC22-Pulse-4.0-win-x64.zip">Download for Windows x64</a> ·
  <a href="CHANGELOG.md">What's new</a> ·
  <a href="https://github.com/timrogoz5-afk/umc22-pulse/issues/new/choose">Report an issue</a>
</p>

**UMC22 Pulse** is an unofficial ASIO driver for recording and mixing in FL Studio. The mixer gives you separate mono inputs for vocals and instruments. In the control panel, you can adjust the buffer size, check estimated latency and watch for audio dropouts.

## Getting started

1. Connect the UMC22 at 48 kHz. Direct ASIO requires Behringer 2.8.40. Source builds include experimental support for Microsoft USB Audio via [Windows shared mode](docs/technical.md#wasapi).
2. Extract `UMC22-Pulse-4.0-win-x64.zip` or [build the DLL from source](#build-from-source). Installing 4.0 replaces the previous copy of Pulse. Keep the [3.5 package](https://github.com/timrogoz5-afk/umc22-pulse/releases/download/v3.5/UMC22-Pulse-3.5-win-x64.zip) in case you need to roll back. To restore 3.5, close FL Studio and run `Install.cmd` from that package.
3. Save your project and close FL Studio. Run `Install.cmd` **as administrator**. It copies an unsigned DLL to `Program Files\UMC22 Pulse` and registers it for all users.
4. In FL Studio x64, go to **F10 → Audio**. Choose **UMC22 Pulse** and **48000 Hz**. Click **Show ASIO panel**, select **256**, enable **MIC/LINE + Instrument** and click **Apply**.

> [!IMPORTANT]
> Source builds default to **48 kHz**. Select **44.1 kHz** in the DAW when supported by the selected backend. If direct ASIO fails, the panel and Check show why Pulse switched to WASAPI. For multiple cards, [select a USB Container ID](docs/technical.md#wasapi).

## Recording with Microsoft USB Audio (source build)

Close FL Studio. After building and installing, run `RecordingMode.cmd` and press **1**. Select UMC22 Pulse, 48 kHz, both inputs and 128 or 256 samples. Check for **WASAPI exclusive** in the Pulse panel. This mode starts when the host opens the inputs, even before recording. Other apps may lose audio while the host holds the device. If exclusive startup fails, Pulse tries shared mode. For simultaneous playback choose **2** in the script and reopen FL Studio. The script leaves the system USB driver unchanged.

## Choosing a buffer size

| Samples | When to use it |
| ---: | --- |
| **128** | Recording with effects if your project plays without clicks |
| **256** | A good starting point for recording vocals or guitar |
| **512** | Everyday use. This is the default setting. |
| **1024** | Mixing with CPU-intensive plugins |
| **2048** | Giving the CPU as much time as possible to process each block |

<p align="center">
  <img src="docs/panel.png" width="415" alt="UMC22 Pulse 3.5 control panel with both inputs enabled and a 256-sample buffer">
</p>

The screenshot shows version 3.5. In 4.0, **I/O errors** appears on its own line. To open the panel outside FL Studio, run `Settings.cmd`. In **Offline** mode, changes take effect the next time the driver starts.

**Buffer duration** shows the length of one block, or 5.33 ms at 256 samples. While the driver is running, the panel also shows the active audio mode, estimated input and output latency, and [error counters](docs/technical.md#counters).

## Recording vocals in FL Studio

1. Plug your microphone into **MIC/LINE 1**. Press **F9** to open the mixer and select an empty **Insert**.
2. Under **IN**, select the mono input `Vocal 1 - MIC LINE`. For a guitar connected to the second input, select `Instrument 2 - INST`.
3. To monitor directly, turn on **Direct Monitor** on the UMC22 and disable monitoring for the same input in FL Studio to avoid hearing it twice.
4. Arm the insert for recording. Choose **Record → Audio, into the playlist as an audio clip** and record a short take. Check the level and timing against your project.

By default, the stereo limiter caps playback peaks at **−1 dBFS** with **2 ms** of lookahead. It leaves the microphone recording untouched. Lower playback volume before enabling **Bypass limiter**. Peaks can reach 0 dBFS. If the input clips, turn down **Gain** on the interface.

## Troubleshooting

- **Inputs missing from the mixer.** Enable both inputs in the panel, click **Apply** and reselect Pulse. Check that Windows allows desktop apps to access the microphone. Close FL Studio and run `MicCheck.cmd`. It shows peak levels for both channels over five seconds without saving audio to disk.
- **Clicks or dropouts.** Increase the buffer size by one step. If **Slow blocks** keeps climbing, bypass CPU-intensive effects or render individual parts to audio.
- **Other apps are silent.** In **BEHRINGER ASIO** mode, the driver may take exclusive control of the interface. Select another audio device in FL Studio to release it.
- **Uninstalling Pulse.** Select another driver, close FL Studio and run `Uninstall.cmd` as administrator. Your user settings are preserved.

## Build from source

Install **stable Rust** for `x86_64-pc-windows-msvc`, **Visual Studio 2022 Build Tools** with the MSVC x64 toolchain and the **Windows SDK**. Run `.\build.cmd` in the project root. It builds the DLL and utilities, tests the audio queues, and lists the local DLL's inputs. Run ResetTest.exe separately to test the panel with a temporary HKCU registry key. The installed driver stays unchanged.

[Driver internals and tests](docs/technical.md) · [Changelog](CHANGELOG.md) · [All releases](https://github.com/timrogoz5-afk/umc22-pulse/releases)
