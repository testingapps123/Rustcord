-- One row per RustCord user. `k` is a SHA-256 of the Discord user ID (never
-- the ID itself); `joined` and `seen` are Unix seconds; `hidden` is the
-- "Show that I use RustCord" setting turned off.
CREATE TABLE IF NOT EXISTS users (
  k      TEXT PRIMARY KEY,
  joined INTEGER NOT NULL,
  seen   INTEGER NOT NULL,
  hidden INTEGER NOT NULL DEFAULT 0
);
