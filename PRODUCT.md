# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Stack

Rust collector and vault. The dashboard is browser HTML, CSS and JavaScript, served optionally by the vault.

## Users

The local datacenter operator wants to see at a glance whether a server or an application needs attention. They run a mix of laptops, NAS devices and Raspberry Pis.

## Product Purpose

Every monitored server samples its local resources and calls its configured application health endpoints. All collectors send observations to a single health vault. The dashboard reads from that vault; it does not contact the collectors or their applications.

## Capabilities and Constraints

- Fleet health first, current issues beside it, servers and their applications underneath.
- Application history is visible alongside each app. The dashboard has no administration or configuration; the history window, sampling rates, thresholds, enrolled collectors, and monitored endpoints live in TOML.
- Running the dashboard is optional. The deployment target is Coolify on Linux.
- The design draft uses labeled sample data; it does not represent a live fleet.

## Product Principles

- Show why something needs attention, not just that it does.
- Distinguish a server threshold breach, an application check failure and a collector that has gone quiet.
- Never present missing or stale readings as healthy.
