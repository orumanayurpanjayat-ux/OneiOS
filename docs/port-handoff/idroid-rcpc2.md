# Native ARM64 unscaled acquire and release instructions

[iDroid 146cedc8](https://github.com/tiann/iDroid/commit/146cedc8e52cae2f658e84b094826f02cdbe780f)
addresses guest programs that use `LDAPUR` or `STLUR` on a CPU without
FEAT_LRCPC2. A CPU can implement the earlier `LDAPR` instruction and still
trap on these unscaled forms. The S24 Ultra and S23 Ultra session logs
63 and 65 contain no matching instruction fault. This compatibility work
comes from [iDroid issue 3780](https://github.com/tiann/iDroid/issues/3780).

The [decoder](../../runtime/ikernel/src/isa_compat/rcpc2.rs) runs only on
an illegal instruction when the Android host lacks `HWCAP_ILRCPC`. It
checks the encoding, signed byte displacement, stack alignment and guest
address range. A load to the zero register still performs the access.
Only a successful instruction advances the guest program counter.

The [two ARM64 helpers](../../runtime/ikernel/src/entry.S) use `LDAR` and
`STLR` for aligned operands. Unaligned loads use a load followed by
`DMB ISHLD`. Unaligned stores use `DMB ISH` before the store. The
[signal dispatcher](../../runtime/ikernel/src/signals.rs) gives lazy
mappings and copy-on-write faults their existing retry path. Remaining
memory faults in the helpers use the same recovery handler as CAS32.

## Validation

Host-tested on Linux x86-64 and cross-built for Android arm64. **Phone
not booted.** Run from `runtime/ikernel` with the Android NDK configured.

```sh
./test-host.sh isa_compat:: -- --test-threads=8
cargo build --locked --target aarch64-linux-android
cargo test --locked --no-run --target aarch64-linux-android
```

Before the change the host dispatcher rejected `0xd901c27f`. All eight
instruction tests passed afterward. Five new tests cover both reported
instructions, native capability gating, every allocated width and operation,
reserved encodings, signed offsets, extension into W and X registers,
unaligned and cross-page accesses, and read-only and inaccessible pages.
The Linux tests use checked process memory copies. The Android test binary
includes an isolated fault test for the assembly helpers. The binary
linked and its instruction and recovery bounds were checked, but it has
not run on a phone.

For a hardware check, stage the matching runtime with `bin/ikernel` on
a phone missing `HWCAP_ILRCPC`. With loader logging enabled the
`software ARM64 instructions` line should include `RCpc2`. Check that a
guest using the reported instructions progresses past them without a
`guest fault` for signal 4 and that the session returns to One UI.
