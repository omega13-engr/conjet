# Interrupted first cohort

Eighteen cases ran on guest implementation `cb66797`: cold/prepared semantic
and cleanup checks passed, with EROFS consistently missing the 30-second idle
gate. The first EROFS VM-restart case failed clean-shutdown verification and
stopped the cohort. Retained loop mounts held their backing disk open.

The independent cleanup audit confirms all owned host processes were reaped and
the scratch engine was removed; guest clean shutdown was **not** verified.
The correction drains boot-local read-only views, then EROFS loop mounts, before
closing the durable disk. The kernel reset/remount regression passed.

These receipts are superseded by the corrected-binary cohort and are not pooled
with it. JSON receipts are losslessly gzip-compressed.
