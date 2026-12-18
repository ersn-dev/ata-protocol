# syntax=docker/dockerfile:1
ARG PYTHON_IMAGE=python:3.12-slim-bookworm@sha256:44cf1793efa7c7a476bb0f2cff81443f4a072c90c1cb127e2924933daa3e8c64
FROM ${PYTHON_IMAGE}
COPY docker/proxy.py /proxy.py
LABEL pilot=parsedown-php-java pilot.role=proxy
USER 65534:65534
ENTRYPOINT ["python3", "/proxy.py"]
