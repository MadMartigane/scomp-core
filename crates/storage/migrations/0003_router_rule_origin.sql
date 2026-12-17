ALTER TABLE router_rules
ADD COLUMN origin TEXT NOT NULL DEFAULT 'user' CHECK (origin IN ('system', 'user'));
