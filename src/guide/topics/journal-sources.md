JOURNAL RECORDING AND INTAKE SOURCES
  An item distilled out of a recorded session carries where it came from.
  Every write verb and `journal log` take `--source 'harness=<h>
  session=<id> ts=<rfc3339>'`, with optional `turn=`, `schema=`, and
  `coverage=` recorded only when an emitter supplies them, plus
  `--item-key <k>` naming one item inside that recording. The coordinate is
  independent of the writer. Arc never opens the recording or stores its
  transcript, credentials or digest. Evidence retries digest the submission.

  That reference is what makes rescanning the same endings cheap. A write
  whose recording and key were already recorded writes nothing and prints
  the existing entry with its disposition: `open`, `no-action`, or
  `consumed:<outcome>`. `journal log <topic> "<message>"
  --source .. --item-key .. --outcome no-action` records the judgment that
  an item needs no work at all, so a later scan is answered without an
  artifact entering any queue. `journal source --harness <h> --session
  <id>` lists everything one recording produced here; `journal
  source-attach <file> --source ..` records a further recording as
  evidence behind an artifact, since one item can be evidenced by several
  sessions. Which project the item lands in stays the caller's choice
  through ordinary anchor resolution: a recorded session directory is
  evidence, never authority to write there.

  An item a person left in an intake outside arc, such as `tray`, is a
  source too: `--source 'intake=<name> item=<id>'`, exactly those two
  fields, the name matching `[a-z][a-z0-9-]{0,31}` and the ID one token of
  at most 128 bytes. Its identity is the intake and the item alone, so a
  keyed repeat by any session, harness or model writes nothing and prints the
  existing entry; the session that writes is still recorded as the writer.
  `journal source --intake <name> --item <id>` lists what the item produced,
  `source-attach` accepts the same spec, and views keyed by session never
  read an intake item as one. `arc catchup` counts open intake items: `arc
  catchup --help`.
