# Cloud agent machines run what CI's Linux job runs (ubuntu-24.04), so a change that
# passes CI also builds here. Rust and the check tools come from scripts/cloud-setup.sh.
FROM ubuntu:24.04

RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        build-essential ca-certificates curl git pkg-config libssl-dev python3 sudo \
    && rm -rf /var/lib/apt/lists/*
