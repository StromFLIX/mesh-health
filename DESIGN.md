# Mesh Health dashboard

An operations status page, not a control panel. The layout reads like a field report: overall state on the left, current issues on the right, and the same inventory of machines below. At narrow widths, keep that same reading order.

- **Typography:** self-hosted Public Sans, strong status headline, tabular numerals for measurements. Let headings and rules do the organizing.
- **Surfaces:** warm paper (`#f6f7f2`), near-white cards, dark evergreen ink (`#1c2924`). Thin natural-gray rules rather than shadows.
- **State:** pale fern and deep green for operational; warm sand and dark rust for attention; pale rose and dark red for disruption; gray-green for unconfirmed readings. Pair every state color with words or a meaningful shape.
- **Hierarchy:** a compact split status panel leads; no masthead or footer. Full-width server groups put machine readings in a small inline band and reserve the body for app history rows. Rows use two columns on wide desktops and one on mobile. Issue rows name their category and point to the server or affected app.
- **Honesty:** show age and missing telemetry. Demo data is visibly labeled. On API failure, replace the fleet verdict with an unconfirmed state rather than retaining an “All good” headline.
- **History:** a single legend explains green up, amber degradation, red failures, and gray unconfirmed intervals. Use distinct shapes as well as color. Current app status and recorded history are independent.
- **Interaction:** refresh automatically without disturbing keyboard focus. History can be read by hover, tap, or arrow keys. No window picker, administration, or gratuitous animation.

References: [Impeccable Operate guidance](https://impeccable.style/designing) and conventional infrastructure status pages.
