FROM alpine:3.22
RUN --mount=type=cache,target=/app/target \
    mkdir -p /app/target/release/build/fixture/out && \
    cp /bin/busybox /app/target/release/build/fixture/out/busybox && \
    /app/target/release/build/fixture/out/busybox true
