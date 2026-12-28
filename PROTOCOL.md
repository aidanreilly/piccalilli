# Protein and Crema SysEx messages

These notes describe the messages that Chutney 1.0.1 exchanges with the Protein and the Crema. They come from analysis of the macOS application for interoperability. The preset dump format is confirmed against a bank of 120 Protein presets. The other messages have not been checked on hardware.

## Differences between the synths

| | Protein | Crema |
|---|---|---|
| Model byte | `2F` | `30` |
| USB ID | `12e6:002f` | `12e6:0030` |

Chutney uses the same code for both synths. The commands, 360 slots, 24-character names, name position, and categories are identical. The Crema values have not been checked on hardware or against a real Crema bank.

## Message layout

| Offset | Value |
|---|---|
| 0 | `F0` |
| 1 | `3E`, Waldorf |
| 2 | `2F`, Protein, or `30`, Crema |
| 3 | Device ID, or `7F` for any device |
| 4 | Command |
| 5 | Sequence number, 0 to 127 |
| 6 | Payload |
| n-2 | Checksum |
| n-1 | `F7` |

The checksum is the low 7 bits of the sum of every byte from offset 1 to the end of the payload.

Slots are sent as two bytes. For slot 1 to 360, subtract 1, then send bits 7 to 9 followed by bits 0 to 6. For example, slot 360 is `02 67`.

## Commands

| Command | Direction | Payload |
|---|---|---|
| `40` | To synth | None. Requests the firmware version, sent to device ID `7F` |
| `41` | From synth | 12 characters of version text |
| `20` | To synth | First slot (2 bytes), slot count (high 7 bits, low 7 bits) |
| `21` | From synth | Total parts, part number, first slot (2 bytes), then 32-byte records |
| `12` | To synth | Slot. Requests a preset |
| `10` | From synth | Total parts, part number, preset data |
| `13` | To synth | Slot, total parts, part number, preset data. Stores a preset |
| `14` | To synth | Slot. Erases a preset |
| `0F` | From synth | Result (2 bytes). Zero means success |

The synth answers every `13` and `14` message with an `0F` message that repeats the sequence number. Chutney waits 3 seconds for it and sends the message up to 3 times.

## Name records

Each 32-byte record holds a 24-byte name followed by the category number. The purpose of the last 7 bytes is unknown. An empty name means an empty slot.

## Preset data

A preset is split across several `10` messages. The sample bank uses 6 for each preset. In the first message:

* Offset 9 is the category.
* Offset 10 to 33 is the name in ASCII, padded with zeros.

A dump doesn't include its slot number.

## Categories

Numbered from 0: Uncategorized, Synth, Pad, Keys, Lead, Bass, Organ, Brass, Mallets, Percussive, Drum, Gated, Atmo, Vocal, Noise, FX, Arp, Sequence, Chord.

## Slot numbers in bank files

Bank files can include a marker before each preset to record its slot. This message is never sent to the synth:

`F0 3E 7D 00 01 00 <slot_high> <slot_low> <checksum> F7`
