# Local storage

On first launch, Heya asks whether to encrypt its local data. Encryption is
selected by default. Existing profiles keep their encryption without another
setup prompt. Change the choice with **Settings → System → Encrypt local data**.

- **Encrypted:** the protocol session, chats, drafts, outbox and cached media
  use SQLCipher. Database keys are derived separately from one random master key
  stored in the OS key store: Secret Service on Linux, Keychain on macOS, or the
  Windows credential store. The OS may ask you to unlock that store when Heya
  connects or opens encrypted saved chats. A missing key cannot be bypassed by
  turning encryption off; decryption needs the original key.
- **Unencrypted:** both databases are ordinary SQLite files. Heya does not read,
  write or unlock the key store in this mode. Anyone who can read the data folder
  can read conversations and copy the saved credentials. Private folder/file
  permissions are retained. Full-disk encryption and OS account security remain
  useful, but are independent of this choice.

Messages on the WhatsApp connection continue to use the protocol's encryption
in either mode. This setting concerns Heya's active local profile only. Files
saved in Downloads, backups, snapshots and other copies are not converted or
securely erased. An unused master-key entry may remain in the key store after
turning encryption off; unencrypted startup does not depend on it.

When the OS key store has not started yet, automatic connection waits and retries
after 2, 4, 8, 16 and then 30 seconds (capped at 30 seconds). Each blocking attempt
finishes before another begins; only the existing async lifecycle task sleeps
between attempts. Cancel connection/window close stops that wait. A dismissed
unlock prompt, denied access, missing key, malformed key or database error is
terminal and requires an explicit retry; plaintext mode bypasses this entirely.

## Deleting everything

**Settings → System → Delete all local data** starts Heya over on this computer.
After confirmation Heya saves a marker (`delete-all-data` beside the profile),
shuts down normally and restarts. The new process deletes, before it opens its
log, settings or databases and before it looks for another instance:

- the keys in the OS key store, unless the profile is unencrypted;
- the profile (`default-v2`: session, chats, drafts, unsent messages, cached
  media) and the pre-release `default` profile;
- `settings.json` and `window-state.json`, the start-at-login entry if Heya's
  setting added it and, on macOS, Heya's user defaults;
- Heya's own startup logs on macOS and Windows.

The marker goes last. A deletion that was interrupted or failed is finished by
the next start; until then Heya opens nothing and only offers to quit. The
profile lock is held throughout, and its empty `session.lock` stays behind. If
the key store refuses to forget a key, the data is still deleted and the startup
log says so; that key no longer opens anything.

On macOS each Heya build is new to the Keychain, because Heya has no Developer ID
signature, so reading a key saved by an earlier build asks for the user's
password; a build signed with a stable local certificate does not (see
[macOS](macos.md)). Deleting needs no secret: Heya finds its items without reading them and
deletes them, with no prompt (`SecKeychainItemDelete`; alpha.8 read each key
first and asked about two times per key). Linux and Windows delete through the
`keyring` crate; an unlocked Secret Service collection is needed on Linux.

Downloads, exported logs, logs written with `--startup-trace`, backups and
snapshots are not touched, and files are deleted rather than overwritten. Heya
does not unlink itself: the old entry stays under **Linked devices** on the phone
until removed there, or use **Unlink** in Settings → Account first. After linking
again, the phone decides how much history it sends; older messages, media,
drafts and unsent messages may not return.

`src/erase_tests.rs` covers this with synthetic profiles and a synthetic key
store, not a real one.

## What the archive keeps

Besides messages and their protocol envelopes, the archive caches media inside
the encrypted database: photo originals (up to 20 MiB) and 640 px previews when
photos are shown, audio and voice notes (up to 20 MiB) when played, video
originals (up to 100 MiB) when played, document previews, video posters,
avatars and map tiles. Map tiles older than 30 days are deleted. Other media
caches are removed only with their message (deletion, edit, expiry); there is
no size budget yet, and freed pages are reused but the file does not shrink.
Each start logs a content-free size breakdown (`Heya storage:` lines on
stderr/the journal); set `HEYA_STORAGE_REPORT=0` to skip it.

## Changing modes

Confirm **Restart Heya**. Finish or cancel an active call, voice recording
or attachment first. Heya uses its normal shutdown to save drafts and release
the protocol and archive, then restarts with a conversion progress dialog.
Conversion needs free space for another copy of both databases. No messages are
sent and no new WhatsApp link is needed for the conversion itself.

The stable profile lock covers both databases and conversion. An unconfigured
profile makes its choice without opening a database or accessing the key store.
For existing data, conversion exports each database with SQLCipher, preserves
schema versions, checks database integrity and syncs the replacements. One
atomic `storage.json` manifest replacement selects their storage mode and data
directory together. The manifest contains no keys or account data.

The original files remain active until both replacements are ready. Failed
exports remove their staging directory and leave the active databases intact.
After a successful commit, old database files and journals are removed. Startup
removes incomplete or obsolete conversion directories left by interruption
before opening data. If cleanup fails, Heya reports it and refuses to open the
profile until cleanup can finish. Never delete the active files or change the
manifest by hand to recover a key or conversion error.

Synthetic tests cover ordinary SQLite startup without a functioning key store,
both conversion directions, legacy profiles, real archive reopen, drafts, queued
sends, media bytes, interrupted exports before/after manifest publication, corrupt
metadata, missing keys and exclusive ownership. Toolkit tests cover first-run
choice, delayed/failed acceptance, duplicate submissions, busy activity rejection
and narrow layouts. These do not establish real OS key-store or live-account
compatibility on another machine.

On Linux, `scripts/ui-offscreen.sh --storage-check /tmp/heya-storage` also checks
the native first-run choice, plaintext archive opening without a session bus/key
store, and preservation of both databases after a failed encryption attempt.
It saves synthetic screenshots for visual inspection. All data is disposable:
archive/conversion cases use `--offline`, and automatic startup uses a synthetic
session with an unavailable test bus. No real account is opened or messaged.
