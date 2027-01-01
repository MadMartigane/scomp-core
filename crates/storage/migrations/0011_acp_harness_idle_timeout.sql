-- Per-harness ACP turn idle timeout override (seconds). The idle deadline is
-- rearmed on every sign of life from the harness, unlike the absolute global
-- cap `turn_timeout_secs`. The constraint mirrors `turn_timeout_secs`: NULL
-- means "use the global default", otherwise >= 1; no upper bound.
ALTER TABLE acp_harnesses
    ADD COLUMN turn_idle_timeout_secs INTEGER CHECK (turn_idle_timeout_secs IS NULL OR turn_idle_timeout_secs >= 1);
