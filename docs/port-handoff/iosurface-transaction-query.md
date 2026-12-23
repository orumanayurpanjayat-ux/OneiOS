# Native IOSurface transaction queries

On the S24 Ultra (24B156), the motion-p and motion-q guest logs contained
68,101 and 65,121 instances of `IOSurfaceQueryTransactionList got non-success
return from kernel` respectively. BackBoard recorded repeated fault backtraces
even at rest. QuartzCore's shared-event lookup calls this query while preparing
surfaces for rendering.

The 24B156 client calls IOSurfaceRoot selector 58 with five input scalars
and three output scalars. iKernel validates the request, including the guest
range for the array of 24-byte records, and checks the caller has the surface
mapped. The transaction append and prune traps remain unsupported, so there
are no entries to enumerate. The query returns three zeros without accessing
the array or signalling any event. Adding transaction producers will require
implementing enumeration together with them.

`cargo test --locked --manifest-path runtime/ikernel/Cargo.toml -- --test-threads=1`
passed 374 unit tests and six root checks, with five ignored. This includes
malformed requests and a query before and after removing a local mapping.

On 15 December 2026 the SM-S928B booted the [published package](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.92)
with [selector 58](https://github.com/akshaynexus/OneiOS/commit/3b818b87).
The two current native traces contained 288,816 decoded entries through
Home and two Control Center cycles. None matched the earlier query fault.
The captures differ in duration and workload, so this verifies the absence
of the fault in this run without establishing a speedup.
See [display intervals and temperatures](../gpu.md#s24-ultra-release-check-on-15-december-2026).
