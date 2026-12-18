# syntax=docker/dockerfile:1
# Build context: the pilot directory (see arm1.Dockerfile.dockerignore: only docker/ helper files).
# Targets: arm1 (unassisted worker), analyst (blind analysis agent; no php, no original source).
ARG PHP_IMAGE=php:8.3-cli-bookworm@sha256:9bdfdeee3c5f245fefb6878dc209be96a0552f698c1f29c9805800d12fdc2ef3
ARG JDK_IMAGE=eclipse-temurin:21-jdk-jammy@sha256:22f88be5b263ffcbe2e2d70eeea13478a6010736146194f0bfb7f68d91d5bbf1
ARG DEBIAN_IMAGE=debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e

FROM ${DEBIAN_IMAGE} AS fetch
ARG OMP_VERSION=19.5.0
ARG OMP_SHA256=121da09c31e57240efcad8d0de15bbd0f6274b8dc662eba7e37821d1f03424c9
ARG PARSEDOWN_SHA=4e433a8d57078645b55d21fd12c887d3ba6ca01e
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl git \
 && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL -o /omp "https://github.com/can1357/oh-my-pi/releases/download/v${OMP_VERSION}/omp-linux-x64" \
 && echo "${OMP_SHA256}  /omp" | sha256sum -c - && chmod 0755 /omp
# Clean copy of Parsedown at the pinned commit; only the source file and its license are kept
# (no upstream test/ directory).
RUN git init -q /pd && cd /pd && git remote add origin https://github.com/erusev/parsedown \
 && git fetch -q --depth 1 origin "${PARSEDOWN_SHA}" && git checkout -q FETCH_HEAD \
 && test "$(git rev-parse HEAD)" = "${PARSEDOWN_SHA}" \
 && mkdir /seed && cp Parsedown.php /seed/ && cp LICENSE.txt /seed/LICENSE

FROM ${JDK_IMAGE} AS jdk

FROM ${PHP_IMAGE} AS arm1
ARG OMP_VERSION=19.5.0
ARG PARSEDOWN_SHA=4e433a8d57078645b55d21fd12c887d3ba6ca01e
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates jq procps \
 && rm -rf /var/lib/apt/lists/*
COPY --from=jdk /opt/java/openjdk /opt/java/openjdk
ENV JAVA_HOME=/opt/java/openjdk PATH=/opt/java/openjdk/bin:$PATH
COPY --from=fetch /omp /usr/local/bin/omp
COPY --from=fetch /seed /opt/seed
COPY docker/entrypoint.sh docker/pilot-omp /usr/local/bin/
RUN chmod 0755 /usr/local/bin/entrypoint.sh /usr/local/bin/pilot-omp && chmod -R a+rX /opt/seed
LABEL pilot=parsedown-php-java pilot.role=arm1 pilot.omp=${OMP_VERSION} pilot.parsedown_sha=${PARSEDOWN_SHA}
ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]

FROM ${DEBIAN_IMAGE} AS analyst
ARG OMP_VERSION=19.5.0
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates jq procps \
 && rm -rf /var/lib/apt/lists/*
COPY --from=fetch /omp /usr/local/bin/omp
COPY docker/entrypoint.sh docker/pilot-omp /usr/local/bin/
RUN chmod 0755 /usr/local/bin/entrypoint.sh /usr/local/bin/pilot-omp
LABEL pilot=parsedown-php-java pilot.role=analyst pilot.omp=${OMP_VERSION}
ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
