# Synthetic Dictate finish harness

This debug-only harness replaces one microphone stream in Parley Dev. It adds no menu, CLI command, or persisted setting. Release builds exclude it.

The normal Dictate key starts the take and cleanup warm-up. A second press runs the real `finish_live`, Parley's Deepgram request options, cleanup, and the real focused-field insertion. Only microphone sampling and real-time audio streaming are bypassed. Pauses and microphone hardware are not tested by a supplied WAV.

1. Install with `./scripts/install-dev-app.sh`. Never use the live app.
2. Create a private scratch directory outside the repo. Generate synthetic 16 kHz mono WAV audio with `/usr/bin/say -o take.wav --file-format=WAVE --data-format=LEI16@16000 --channels=1 'Synthetic words'`.
3. Quit only Dev, then launch it with `open -a "$HOME/Applications/Parley Dev.app" --env PARLEY_DICTATE_E2E=/absolute/scratch/directory`. Do not start a second copy.
4. Copy one synthetic WAV to `input.wav` in that directory. Focus a new empty TextEdit document. Press Dev's Dictate key twice, with time for warm-up between presses.
5. Read `result.json`, compare its selected text with TextEdit's Accessibility value, and check the Dev log's cleanup status. Test recovery through the actual status menu separately. If its status item is covered or off-screen, create an empty `open-menu` file in the harness directory. The Dev UI presses its own status button, so AppKit opens the same menu and calls its delegate. The callback writes `menu.json` with only `original_visible`. Use Accessibility to inspect and choose the real menu item.

The harness renames `input.wav` to `consumed.wav` once. The next take uses the real microphone unless a new input is supplied. It refuses audio longer than 100 seconds. `result.json` includes the original transcript, selected text, engine, delivery outcome, original-recovery availability, and elapsed time from entering Finish through delivery confirmation. It contains synthetic text only when the harness consumes a WAV. The elapsed time excludes key-event dispatch and the UI's scheduling delay.

Use only synthetic speech. Never feed user audio or private fixtures through this harness. Limit the entire test run to 20 Deepgram requests and 10 minutes of audio, including retries and Verbatim comparisons. The harness uses Parley's own credential lookup and never reads or copies credentials itself.

At the end, restore the wording setting, close the test document without saving, and restart Dev without `PARLEY_DICTATE_E2E`. No model or microphone test requires the live Parley app to stop.
