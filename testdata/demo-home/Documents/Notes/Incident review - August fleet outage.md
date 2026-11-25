# Incident review: August 14 fleet telemetry outage

## Summary

For 47 minutes, robots in the Reno and Tracy warehouses stopped reporting position. Operators could not see where robots were and paused picking.

## Root cause

A certificate on the telemetry gateway expired. The renewal job had been failing silently for three weeks because its alert routed to a deleted Slack channel.

## Action items

- Alert on certificates expiring within 21 days (owner: Daniel)

- Audit alert routing for deleted channels (owner: Wei)

- Add a gateway health check to the operator dashboard (owner: Fatima)
