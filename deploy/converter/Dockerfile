# The program that converts files for Write, with the converters it uses. Build it from the repository's folder:
#   docker build -t silicon-write-converter -f deploy/converter/Dockerfile .
FROM rust:1-trixie AS source
WORKDIR /src
COPY . .

FROM source AS build
# `touch`: see ../../Dockerfile.
RUN --mount=type=cache,id=silicon-write-cargo,sharing=locked,target=/usr/local/cargo/registry \
    --mount=type=cache,id=silicon-write-git,sharing=locked,target=/usr/local/cargo/git \
    --mount=type=cache,id=silicon-write-target,target=/src/target \
    find crates -type f -exec touch {} + && cargo build --release --locked -p write-converter && install -D target/release/write-converter /out/converter

# LibreOffice without a screen, Poppler (pdftotext, pdfinfo), ffmpeg, a font, and the Pandoc production uses,
# checked by its checksum. Debian's own Pandoc is years older.
FROM debian:13-slim AS programs
ARG PANDOC_VERSION=3.12.1
RUN set -eu; export DEBIAN_FRONTEND=noninteractive; \
    apt-get update -qq; \
    apt-get install -y -qq --no-install-recommends ca-certificates curl libreoffice-writer-nogui poppler-utils ffmpeg fonts-dejavu-core >/dev/null; \
    arch="$(dpkg --print-architecture)"; \
    case "$arch" in \
      arm64) sum=38f44718c0cb15cb81fc31026bd68c33e8628ca5f7ab15ca86494a7f24f7b8e4 ;; \
      amd64) sum=b4217ac7c54067c442f9d4cd38bcd0c184a43f3e7053431a12263a6f92a33ba2 ;; \
    esac; \
    curl -fsSL --retry 3 -o /tmp/pandoc.deb "https://github.com/jgm/pandoc/releases/download/$PANDOC_VERSION/pandoc-$PANDOC_VERSION-1-$arch.deb"; \
    echo "$sum  /tmp/pandoc.deb" | sha256sum --check --strict; \
    dpkg -i /tmp/pandoc.deb >/dev/null; \
    apt-get purge -y -qq --auto-remove ca-certificates curl >/dev/null; \
    rm -rf /tmp/* /var/lib/apt/lists/* /var/log/* /usr/share/doc /usr/share/man; \
    fc-cache -f
# LibreOffice looks its user up here. For one without a line it ignores HOME, wants its profile in
# /libreoffice at the top of the disk, and can't start.
RUN echo 'converter:x:65532:65532::/nonexistent:/usr/sbin/nologin' >> /etc/passwd && echo 'converter:x:65532:' >> /etc/group

# Only for tests (deploy/pods/box-tests.sh): the tests of the box around the converters, in the same system.
FROM source AS box-tests-build
RUN --mount=type=cache,id=silicon-write-cargo,sharing=locked,target=/usr/local/cargo/registry \
    --mount=type=cache,id=silicon-write-git,sharing=locked,target=/usr/local/cargo/git \
    --mount=type=cache,id=silicon-write-target,target=/src/target \
    find crates -type f -exec touch {} + && program="$(cargo test --locked -p confine --no-run --message-format=json | grep -o '"executable":"[^"]*confine-[^"]*"' | tail -1 | cut -d'"' -f4)" \
 && install -D "$program" /out/box-tests
FROM programs AS box-tests
COPY --from=box-tests-build /out/box-tests /box-tests
ENV CONFINE_TEST_PROGRAMS=1
USER 65532
ENTRYPOINT ["/box-tests"]

FROM programs
COPY --from=build /out/converter /converter
USER 65532
EXPOSE 8080
ENTRYPOINT ["/converter"]
