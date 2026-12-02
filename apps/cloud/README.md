# apps/cloud

Reserved for the Pons cloud tier: a server that speaks the same RPC API as the
local daemon (`ponsd`), so a local daemon can act as a cache in front of it.
That lets a repo's source of truth live on always-on hardware, and lets a small
team share one.

Nothing is built here yet. See [docs/SPEC.md](../../docs/SPEC.md), milestone 5.
