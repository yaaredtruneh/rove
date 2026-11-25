# Design doc: telemetry ingest v2

## Problem

The current pipeline fans each robot message out to six Kafka topics. End-to-end p99 latency is nine seconds and costs are growing linearly with the fleet.

## Proposal

Write every message once to a partitioned write-ahead log keyed by robot ID. Consumers read the log directly. Compaction keeps the latest state per robot for the dashboard.

## Alternatives considered

Keep Kafka and add more partitions; this reduces latency but not cost. Use a time-series database directly; rejected because replay is required for the simulation team.
