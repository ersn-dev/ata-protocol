# syntax=docker/dockerfile:1
# Build context: the repository root (see arm2.Dockerfile.dockerignore). The Rust toolchain and the
# ata sources stay in the build stage; the final image gets only the binaries and the two agent docs.
# Requires the pilot-parsedown/arm1 image to exist (run.sh build builds it first).
ARG RUST_IMAGE=rust:1.100.1-bookworm@sha256:348bbd81d9ca743b08e1093f830fb4c0460cedbf34e99689bb8f68872a33efd8

FROM ${RUST_IMAGE} AS ata-build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p ata-cli -p ata-mcp

FROM pilot-parsedown/arm1:local AS arm2
ARG ATA_SHA=unknown
ARG ATA_DIRTY=unknown
COPY --from=ata-build /src/target/release/ata /src/target/release/ata-mcp /usr/local/bin/
COPY --from=ata-build /src/docs/agents.md /opt/ata-docs/agents.md
COPY --from=ata-build /src/tools/README.md /opt/ata-docs/tools-README.md
RUN chmod -R a+rX /opt/ata-docs
LABEL pilot=parsedown-php-java pilot.role=arm2 pilot.ata_sha=${ATA_SHA} pilot.ata_dirty=${ATA_DIRTY}
