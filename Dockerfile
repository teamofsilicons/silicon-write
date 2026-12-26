# Write's backend: one program and nothing else. It has no converters; those are in deploy/converter/Dockerfile.
#   docker build -t silicon-write .
FROM rust:1-trixie AS build
WORKDIR /src
COPY . .
# One build at a time uses these folders: Cargo's own lock is outside them, and both images are built at once.
RUN --mount=type=cache,id=silicon-write-cargo,sharing=locked,target=/usr/local/cargo/registry \
    --mount=type=cache,id=silicon-write-git,sharing=locked,target=/usr/local/cargo/git \
    --mount=type=cache,id=silicon-write-target,target=/src/target \
    cargo build --release --locked -p write-api && install -D target/release/write-api /out/write-api

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /out/write-api /write-api
ENV WRITE_BIND=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["/write-api"]
CMD ["serve"]
