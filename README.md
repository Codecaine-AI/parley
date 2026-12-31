# Parley

Show a coding agent what went wrong on your Mac. Record the problem, point to the part that matters, and explain what you expected. Parley gives the agent annotated screenshots and a transcript tied to your clicks and marks.

| To do this | Parley | Parley Dev |
| --- | --- | --- |
| Start or finish a screen recording | ⌥⇧S | ⌃⌥S |
| Send the front window to Knowledge Intake | ⌥⇧C | ⌃⌥C |
| Dictate into a text field | Right Option | Right Control |

## Usage

1. Move the pointer to the display you want to record. Press **⌥⇧S** and release the keys.
2. Reproduce the problem. Hold **Shift** and move the pointer to draw. Say what should happen.
3. Press **⌥⇧S** again to finish. Wait for Parley to copy the summary.
4. Press **⌘V** in your agent’s chat. Review the text and send it.

The paste includes **local file paths**. An agent on this Mac can open the images directly. For a remote chat, use **Copy image** to attach the contact sheet, or [export a video](#export-as-video).

### Capture controls

- Click another display to move the recording and controls there. Shift-click moves there and drops a pin. Moving the pointer alone keeps the current display.
- To limit what you record, select **Choose What to Record…** in the menu bar. Pick a window or drag out an area.
- **Shift-click** drops a numbered pin. **Shift-drag** draws a box with Accessibility access. **⌘Z** undoes the last stroke.
- **Esc** pauses. Press **⌥⇧S** to resume, or **Esc** again to discard. Parley cuts paused time from the recording when you finish.

### Capture

**⌥⇧C** sends a single app shot to the Knowledge server’s Intake. With T3 Code connected, Parley opens the new thread and starts dictation once the composer has focus. Tap the Dictate key to insert your words. You send the message yourself.

### Dictate

Click a text field. Tap **Right Option** to speak and tap it again to insert the transcript. **Esc** pauses, and a second **Esc** cancels. Change the key or choose hold-to-talk in **Settings → Shortcuts**.

### Switch between Dictate and Annotate

Press **⌥⇧S** while dictating to start Annotate with the same microphone. You can switch at any time. Tap the Dictate key alone to stop screen capture and continue speaking. In hold mode, release the key to return paused. A modifier chord leaves Annotate in place.

- Press **⌥⇧S** again from Dictate to continue with your earlier marks. A window or area keeps its original scope. Start iPhone recordings separately.
- Cancel an added annotation to return to Dictate paused. Your words before and during that addition stay available. Cancel the paused dictation only to discard the take.
- Finish in **Dictate** to insert all unpaused speech once. Parley discards the screen draft.
- Finish in **Annotate** to save one recording. Only speech from active screen intervals goes into its audio and transcript.

**Show Private Speech in Finder** opens local WAV files for speech outside the finished recording. A failed mixed dictation with no transcript can also leave a WAV here. These files stay outside the capture and dictation queues. Parley skips this copy for protected fields. Delete the files in Finder when you no longer need them.

## Install

Build Codecaine’s fork from source on macOS 15 or later. Install Rust with Cargo, Python 3 and Xcode with the Metal toolchain. Run these commands from the repository root.

```sh
cargo fetch --locked
python3 scripts/setup-local-signing.py
./scripts/install-app.sh
```

The installer builds offline, signs and starts `/Applications/Parley.app`, and links `parley` in `~/bin` and `/usr/local/bin`. Run the installer again to update. Reuse the signing identity so macOS remembers your permissions.

### Welcome and permissions

Grant Screen Recording for video, Microphone for narration and Accessibility for drawing controls and text insertion. Check **System Settings → Privacy & Security** if a permission is missing.

### Test alongside Parley

```sh
./scripts/install-dev-app.sh
open -a "$HOME/Applications/Parley Dev.app"
```

Installation leaves Dev stopped. It does not start at login. Select **Quit Parley Dev** in its menu when you finish. Dev also quits after 30 idle minutes. **Quit Parley** controls the live app separately.

Parley Dev runs alongside the live app. It has separate permissions, settings in `~/.config/parley-dev/` and captures in `~/Library/Application Support/parley-dev/captures/`. Use `parley-dev` for its recordings. Keep the signed app installed so clearing the Rust build directory leaves its permissions intact.

## Agents

Each recording gets a `.parley` folder under `~/Library/Application Support/parley/captures/` by default. Open `contact-sheet.png` first. Match its numbers to the transcript and events in `summary.md`, then inspect the corresponding images in `frames/`. Tools can read `parley.json` for structured data.

```sh
parley preview latest              # Review the recording
parley inspect latest --marks      # Find the numbered marks
parley zoom latest --at 0:12       # See nearby frames
parley send latest --clipboard     # Copy the summary again
parley skill                       # Print the agent instructions
```

Replace `latest` with a bundle path to revisit an older recording. To install the [Parley skill](https://github.com/Codecaine-AI/parley/blob/main/skills/parley/SKILL.md), run `bunx skills add Codecaine-AI/parley`.

### Auto-crop (Screen captures)

Parley crops the contact sheet around your activity. The original recording can still contain the whole display. Check it before sharing.

### Export as video

`parley export latest` saves an MP4 with audio, marks and click effects in `~/Movies/Parley/`. Add `--zoom` to follow the action or `--crop full` to show the full recording.

## Settings

Use the menu bar to open Settings. The live app stores its preferences in `~/.config/parley/config.json`.

### App context

**Settings → Recording → Save app state** is off by default. Enable it to identify the controls behind clicks and marks. App shots can include visible text and URLs.

### Transcription

#### Deepgram, Apple or Hex

Parley prefers Deepgram when configured and falls back to Apple Speech. Set `"transcriber": "apple"` to choose Apple directly. Screen recordings also support Hex.

#### Your own model (command)

Choose `"transcriber": "command"` for a custom recording transcriber. See the [transcription guide](https://github.com/Codecaine-AI/parley/blob/main/docs/10-system-design/35-transcription/doc.json) for its input and output format.

### Work trail to the Hub

A configured Hub receives dictations, app shots and finished recordings, including audio and video. The live app reads the addresses, certificate and device token from `~/.config/parley/hub/`. Parley Dev requires its own `hubUrl`. Set `"hubUrl": "off"` to disable Hub uploads. This setting does not disable Knowledge Intake or cloud transcription.

### Keeping captures small

**Settings → Storage → Keep recordings** defaults to Forever. Choose a limit to move older media to the Trash first and whole bundles later. Once the video is gone, you can still read the summary and keyframes until the bundle expires.

## iPhone

Connect an iPhone by cable and choose **iPhone** in the recording picker. Run `parley devices` to check whether the Mac sees it.

### ParleyKit (iOS)

Apps with [ParleyKit](https://github.com/Codecaine-AI/parley/tree/main/Sources/ParleyKit) can record in place with a three-finger long press. Transfer the matching MP4 and timeline JSON to `~/Downloads/`. Run `parley import --clipboard` to import the newest pair and copy its summary.

#### Sending to an HTTPS endpoint

For direct delivery, configure the receiving endpoint in the iOS app. Check the destination before sending a recording.

#### Headless ingest server (`parley serve`)

Run `parley serve` on a Mac to receive ParleyKit recordings without the menu bar app. See `parley serve --help` for port and USB options.

## Reference

- [Build, test and install](https://github.com/Codecaine-AI/parley/blob/main/docs/40-guides/10-build-test-and-install/doc.json)
- [Command-line reference](https://github.com/Codecaine-AI/parley/blob/main/docs/40-guides/20-command-line/doc.json)
- [Capture bundle](https://github.com/Codecaine-AI/parley/blob/main/docs/10-system-design/20-capture-bundle/doc.json)
- [App state and privacy](https://github.com/Codecaine-AI/parley/blob/main/docs/10-system-design/40-app-state-and-privacy/doc.json)
- [Hub and work trail](https://github.com/Codecaine-AI/parley/blob/main/docs/30-implementation/30-hub-and-work-trail/doc.json)

Parley is Codecaine’s fork of Kit Langton’s Scrawl. Existing `.scrawl` bundles still open. On first launch, Parley copies legacy settings, captures and logs and keeps the originals.

## License

MIT. See [LICENSE](LICENSE).

### THIRD_PARTY

`helper/PermissionPanel.swift` adapts code and tuning from two MIT-licensed projects:

- [AskForPermission](https://github.com/riko2chen/AskForPermission), Copyright (c) 2026 Riko: the
  flight along a quadratic Bézier, waiting for the System Settings window to settle, following it
  through the window server, and the race that resolves a drop.
- [PermissionFlow](https://github.com/jaywcjlove/PermissionFlow), Copyright (c) 2026 小弟调调: the
  Privacy pane deep links and macOS 27's "Device Control and Data Access" name for Accessibility.

Both are under the MIT License: permission is hereby granted, free of charge, to any person
obtaining a copy of this software and associated documentation files (the "Software"), to deal in
the Software without restriction, including without limitation the rights to use, copy, modify,
merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to
whom the Software is furnished to do so, subject to the following conditions: The above copyright
notice and this permission notice shall be included in all copies or substantial portions of the
Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED,
INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES
OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
