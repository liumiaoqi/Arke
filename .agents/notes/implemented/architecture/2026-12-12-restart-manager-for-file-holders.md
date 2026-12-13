# Agent Note: File holders from the Restart Manager, not Sysinternals Handle

Status: implemented

## Problem

The Properties window's "Open handles" card ran `handle64.exe` on the item. In one
session it stayed inside `NtQueryObject` for more than ten seconds, and the card's
timeout killed it. A procdump of the child showed:

- the main thread in `KERNELBASE!WaitForSingleObjectEx`,
- a worker in `ntdll!NtQueryObject` with `rdx = 1` (`ObjectNameInformation`) on a
  `File` handle.

Bare runs of the same command on the same file took 0.6-0.9 s, also from a
console-less parent with piped output, and four concurrent runs took under a second.
A per-process bisect found no single owner. The blocking call is a known Windows
trap: querying the name of some handles waits on the object's state.

A timeout with partial output is legible but does not answer the question the card
exists for: who holds this file.

## Decision

The card reads the holders from the Windows Restart Manager, through
`arke-platform`'s existing `inuse` module (the one file operations already use to say
"open in Word (PID 1234)"), now exposed as `arke_platform::holders`. The Restart
Manager is the API installers use for exactly this question; it needs no admin for
the user's own processes.

`handle64.exe` is no longer run by the card. It stays available as a copyable
command in the card ("Fallback"), for the handle types the Restart Manager does not
report. The command is generated with the real path and copied through the
Properties window's existing clipboard path.

## Alternatives considered

- **Keep Handle with the timeout.** It never answers for the file that reproduces,
  and a longer timeout only leaves a longer stall. Kept as the fallback command.
- **Bisect processes with `handle -p <pid>`.** Diagnosis only; no single owner was
  found, and `-p` may filter the output rather than limit the enumeration.
- **Enumerate handles ourselves with `NtQuerySystemInformation` + `NtQueryObject`.**
  Repeats the same blocking call; that is the trap, not the fix.
- **Only the Windows security page.** It shows the ACL, not which program has the
  item open.

## Consequences

- Holders show as an app name and a pid; the handle type and access mask are gone
  from the card (the copied Handle command still gives them).
- The Restart Manager needs no admin for the user's own processes; processes of
  other users can still be hidden.
- No timeout machinery remains in the card.

## Testing

- `arke-platform`'s `inuse` tests hold a file open in another process and check the
  holder comes back.
- The app's source checks, clippy and unit tests pass.
