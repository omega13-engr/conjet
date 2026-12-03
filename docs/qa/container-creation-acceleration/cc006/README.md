# CC-006: EROFS experiment deferred at its prerequisite gate

No EROFS backend or kernel change is made. The actual staged guest reports kernel
`6.12.86-conjet` with EROFS absent from `/proc/filesystems` in every CC-001–004
receipt. This establishes that EROFS is not registered in the running guest; it
does not by itself prove the kernel build configuration lacks every loadable module.

The CC-005 immutable-index trust/publication prerequisite is not established.
After SHA acceleration, the CC-003 parent shared diagnostic attributes 0.860 seconds
of nested guest wall time to filesystem construction, versus 2.383 seconds to
parent receipt/tree handling. These sums span containers and are not a critical
path or additive host wall time. They do not justify replacing the storage format
before the integrity contract is satisfied.

The plan gates this prototype on CC-005 and evidence that remaining materialization
is worth replacing. Those conditions are not met. No erofs-utils package is installed,
no custom filesystem is written, and no automatic kernel upgrade is attempted.
Future work must first establish supported kernel/tool versions, exact metadata and
ownership/link semantics, artifact integrity and publication, then measure complete
conversion plus create cost for the single PostgreSQL fixture. Current directories
and all validation/durability barriers remain selected.
