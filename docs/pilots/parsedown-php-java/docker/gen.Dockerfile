# syntax=docker/dockerfile:1
# Freezes cases.json and cases_ext.json from the original Parsedown.php. Contains php, the pinned
# source and its upstream test/data/*.md; the generators, case sources and the vendored CommonMark spec
# (evaluator/vendor/) are mounted at run time.
ARG PHP_IMAGE=php:8.3-cli-bookworm@sha256:9bdfdeee3c5f245fefb6878dc209be96a0552f698c1f29c9805800d12fdc2ef3
ARG DEBIAN_IMAGE=debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
FROM ${DEBIAN_IMAGE} AS fetch
ARG PARSEDOWN_SHA=4e433a8d57078645b55d21fd12c887d3ba6ca01e
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates git \
 && rm -rf /var/lib/apt/lists/*
RUN git init -q /pd && cd /pd && git remote add origin https://github.com/erusev/parsedown \
 && git fetch -q --depth 1 origin "${PARSEDOWN_SHA}" && git checkout -q FETCH_HEAD \
 && test "$(git rev-parse HEAD)" = "${PARSEDOWN_SHA}" \
 && mkdir /pd-test-data && cp test/data/*.md /pd-test-data/
FROM ${PHP_IMAGE}
COPY --from=fetch /pd/Parsedown.php /opt/parsedown/Parsedown.php
COPY --from=fetch /pd-test-data /opt/parsedown/test-data
LABEL pilot=parsedown-php-java pilot.role=gen
