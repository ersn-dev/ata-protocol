# syntax=docker/dockerfile:1
# Hidden evaluator runtime: JDK only. No php, no network at run time. The evaluator directory is
# mounted read-only at run time and never copied into any image.
ARG JDK_IMAGE=eclipse-temurin:21-jdk-jammy@sha256:22f88be5b263ffcbe2e2d70eeea13478a6010736146194f0bfb7f68d91d5bbf1
FROM ${JDK_IMAGE}
LABEL pilot=parsedown-php-java pilot.role=eval
