# Piccalilli

Piccalilli is a preset librarian for the Waldorf Protein and Crema on Linux. You can browse all 360 slots, copy presets to and from a folder on disk, and rename, move, delete, back up and restore them over USB.

Waldorf's own librarian is called Chutney. Piccalilli is a British relish and a close cousin of chutney. It's a different jar from the same shelf.

## About the project

Piccalilli is an independent project with no connection to Waldorf Music. It does the same job as Waldorf's Chutney, which runs on macOS and Windows only.

## Supported synths

* Waldorf Protein
* Waldorf Crema

Both have 360 slots and work the same way in Piccalilli. Their sounds aren't interchangeable, so Piccalilli won't write a Protein preset to a Crema, or the other way round. You can keep both kinds in one library.

> **Note:** Crema support is based on how Waldorf's Chutney 1.0.1 talks to it. It's been tested with a simulated Crema, not a real one.

## Installing

Download the latest `.tar.gz` file from the [releases page](https://github.com/aidanreilly/piccalilli/releases/latest), then unpack it and run the install script. For example, for version 0.2.0:

```
curl -LO https://github.com/aidanreilly/piccalilli/releases/download/0.2.0/piccalilli-0.2.0-x86_64-linux.tar.gz
tar -xzf piccalilli-0.2.0-x86_64-linux.tar.gz
cd piccalilli-0.2.0-x86_64-linux
./install.sh
```

This copies the program to `~/.local/bin/piccalilli` and adds it to your application menu. Run `./install.sh --remove` to uninstall it.

The binary is for 64-bit x86 and requires glibc 2.28 or later. It also requires OpenGL, which nearly every desktop has already.

## Getting started

1. Update the synth to the latest firmware.
2. Close any program that uses the synth's MIDI port, for example a DAW.
3. Plug in the synth with a USB cable and start Piccalilli. It connects by itself.

If you want to look around without a synth, start it with a simulated one:

```
$ piccalilli --simulate
```

This simulates a Protein. For a Crema, use `piccalilli --simulate=crema`.

## Using it

* Drag presets between the library and the synth. Dropping several presets on a slot fills that slot and the ones after it.
* Drag a preset to another slot on the synth to move it. If the slot is in use, you can swap the two or replace what's there.
* Right-click a preset to rename it, change its category or delete it.
* Use Ctrl or Shift when you click to select several presets.
* Use "Import" to split a `.syx` bank into single presets. You can also drop files on the window.

## Backups

Before the first change in each connection, Piccalilli reads every preset on the synth and saves them to one file in `~/Music/Piccalilli/Backups`. If that backup fails, nothing is written.

"Restore" puts the presets in a backup back in their original slots. Slots that were empty when you made the backup are left alone.

Files that you delete from the library move to its `Deleted` folder.

## Oh no! It can't connect

* "Another program is using the synth": raw MIDI ports have one user at a time. Close the other program and connect again.
* "No permission to open /dev/snd/...": add yourself to the `audio` group, then log out and back in:

  ```
  $ sudo usermod -aG audio $USER
  ```
* "No reply from the synth": check the firmware version, and set the device ID to 0 in the synth's MIDI settings.

To check that Linux sees the synth, look for the USB ID `12e6:002f` (Protein) or `12e6:0030` (Crema):

```
$ cat /proc/asound/card*/usbid
```

## Building from source

You require a recent Rust toolchain. No ALSA headers are required.

```
$ cargo build --release
```

To install your build, copy it next to the install script and run the script:

```
cp target/release/piccalilli .
./install.sh
```

Run the tests with `cargo test`. Set `PICCALILLI_TEST_BANK` to the path of a real bank to include it in the tests.

## To do

* Test on real hardware!
* Export selected library presets as a bank.
* Support the Crema. It appears to use the same messages with model ID `0x30`.

The MIDI messages are described in [PROTOCOL.md](PROTOCOL.md).
