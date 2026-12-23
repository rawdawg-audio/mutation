# Security Policy

## Supported versions

Only the latest commit on `main` and the latest published release are supported. There are no
maintained release branches. (Nothing has been released yet.)

## Reporting a vulnerability

Please **do not open a public issue** for security problems. Report them privately through
[GitHub private vulnerability reporting](https://github.com/rawdawg-audio/mutation/security/advisories/new).
Include the affected version or commit, the plugin format (CLAP or VST3), the host, the steps or
file that reproduce it, and the impact you expect. You should get an acknowledgement within a week.

## What counts as a security issue

Mutation is native code that runs inside a host's process. It reads state that hosts store in
sessions and preset files (`.mutationpreset`) that people exchange, and it processes audio and
parameter events it does not control. These are treated as security issues:

- a crafted state or preset document that crashes the plugin, hangs it, makes it allocate without
  bound, or is partly applied instead of being rejected as a whole;
- a preset import or export that reads or writes files outside the path the user gave (path
  traversal, symlinks);
- audio input (including NaN, infinities, denormals and samples far above full scale), parameter
  values or automation (including malformed, non-finite and far out-of-range values, out-of-order
  or out-of-block offsets, and floods of events) that make the plugin emit non-finite samples,
  exceed its documented bounds (the wet signal at most 0.99, the output never above the larger of
  that and the delayed input), do unbounded work, or block, allocate or panic on the audio thread;
- any admitted combination of settings that makes the spectral feedback grow without bound, ring
  forever, or produce sound out of silence;
- memory-safety problems in the plugin's own `unsafe` code (the CLAP and VST3 adapters, the
  editor's window embedding, FFI), including buffer counts and pointers a host passes;
- release archives that do not match the published checksums or the tagged source.

Not security issues:

- a crash, hang or limitation **inside a host** that follows from the host's own behaviour while
  Mutation stays within the plugin standard (use the "Host compatibility" issue form);
- audio dropouts, wrong sound or other bugs without a security impact (use a bug report);
- the editor not opening on a machine without a working OpenGL driver (a documented limitation).

Releases are unsigned until the maintainer decides on signing; verify downloads with the
`SHA256SUMS.txt` attached to each release, and the files of a package with the `SHA256SUMS` inside
it.
