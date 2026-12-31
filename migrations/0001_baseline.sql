-- Filament inventory: complete schema. Builds an empty database.
-- Every time is UTC text like 2026-12-30T17:05:00Z; the checks reject anything else.

CREATE TABLE operations (
  key TEXT PRIMARY KEY NOT NULL,
  tool TEXT NOT NULL,
  request TEXT NOT NULL CHECK (json_valid(request)),
  result TEXT NOT NULL CHECK (json_valid(result)),
  at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')) CHECK (at IS strftime('%Y-%m-%dT%H:%M:%SZ', at))
);

CREATE TABLE filaments (
  id INTEGER PRIMARY KEY,
  brand TEXT NOT NULL COLLATE NOCASE,
  line TEXT NOT NULL DEFAULT '' COLLATE NOCASE,
  material TEXT NOT NULL COLLATE NOCASE,
  color TEXT NOT NULL COLLATE NOCASE,
  diameter_mm REAL NOT NULL DEFAULT 1.75,
  hex TEXT CHECK (hex GLOB '#[0-9A-F][0-9A-F][0-9A-F][0-9A-F][0-9A-F][0-9A-F]'),
  hex_source TEXT CHECK (hex_source IN ('measured', 'filamentcolors', 'maker', 'guess')),
  finish TEXT,
  density_g_cm3 REAL CHECK (density_g_cm3 > 0),
  td_mm REAL CHECK (td_mm >= 0),
  sku TEXT,
  nozzle_min_c INTEGER,
  nozzle_max_c INTEGER,
  bed_min_c INTEGER,
  bed_max_c INTEGER,
  notes TEXT,
  UNIQUE (brand, line, material, color, diameter_mm)
);

-- empty_g is the best figure. low and high hold a reported range, when there is one.
CREATE TABLE spool_types (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL UNIQUE COLLATE NOCASE,
  empty_g REAL CHECK (empty_g > 0),
  empty_low_g REAL CHECK (empty_low_g > 0),
  empty_high_g REAL,
  empty_source TEXT CHECK (empty_source IN ('measured', 'label', 'published', 'reported')),
  notes TEXT,
  CHECK ((empty_g IS NULL) = (empty_source IS NULL)),
  CHECK ((empty_low_g IS NULL) = (empty_high_g IS NULL)),
  CHECK (empty_low_g IS NULL OR (empty_g IS NOT NULL AND empty_low_g <= empty_g AND empty_g <= empty_high_g))
);

CREATE TABLE places (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL UNIQUE COLLATE NOCASE,
  kind TEXT NOT NULL CHECK (kind IN ('box', 'dryer', 'ams', 'printer', 'shelf')),
  capacity INTEGER CHECK (capacity > 0),
  beads TEXT,
  beads_g INTEGER CHECK (beads_g > 0),
  beads_days INTEGER CHECK (beads_days > 0),
  notes TEXT,
  retired_at TEXT CHECK (retired_at IS strftime('%Y-%m-%dT%H:%M:%SZ', retired_at))
);

CREATE TABLE place_events (
  id INTEGER PRIMARY KEY,
  place_id INTEGER NOT NULL REFERENCES places (id),
  kind TEXT NOT NULL CHECK (kind IN ('beads_changed', 'humidity')),
  rh_pct REAL CHECK (rh_pct BETWEEN 0 AND 100),
  note TEXT,
  at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')) CHECK (at IS strftime('%Y-%m-%dT%H:%M:%SZ', at)),
  CHECK ((kind = 'humidity') = (rh_pct IS NOT NULL))
);
CREATE INDEX place_events_place ON place_events (place_id, kind, at);

-- id is the number on the sticker. home_id is where a spool usually lives; it holds no space.
-- empty_g is this spool's own measured empty weight and beats its type's figure.
CREATE TABLE spools (
  id INTEGER PRIMARY KEY CHECK (id > 0),
  filament_id INTEGER NOT NULL REFERENCES filaments (id),
  spool_type_id INTEGER REFERENCES spool_types (id),
  empty_g REAL CHECK (empty_g > 0),
  place_id INTEGER REFERENCES places (id),
  slot TEXT COLLATE NOCASE,
  home_id INTEGER REFERENCES places (id),
  lot TEXT,
  dried_at TEXT CHECK (dried_at IS strftime('%Y-%m-%dT%H:%M:%SZ', dried_at)),
  notes TEXT,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')) CHECK (created_at IS strftime('%Y-%m-%dT%H:%M:%SZ', created_at)),
  finished_at TEXT CHECK (finished_at IS strftime('%Y-%m-%dT%H:%M:%SZ', finished_at)),
  CHECK (slot IS NULL OR place_id IS NOT NULL),
  CHECK (finished_at IS NULL OR place_id IS NULL)
);
CREATE INDEX spools_filament ON spools (filament_id);
CREATE INDEX spools_place ON spools (place_id);
CREATE INDEX spools_home ON spools (home_id);
CREATE UNIQUE INDEX spools_slot ON spools (place_id, slot) WHERE slot IS NOT NULL;

CREATE TABLE reservations (
  id INTEGER PRIMARY KEY,
  project TEXT NOT NULL COLLATE NOCASE,
  spool_id INTEGER NOT NULL REFERENCES spools (id),
  grams REAL NOT NULL CHECK (grams > 0),
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')) CHECK (created_at IS strftime('%Y-%m-%dT%H:%M:%SZ', created_at)),
  closed_at TEXT CHECK (closed_at IS strftime('%Y-%m-%dT%H:%M:%SZ', closed_at)),
  closed_reason TEXT CHECK (closed_reason IN ('released', 'spool finished')),
  CHECK ((closed_at IS NULL) = (closed_reason IS NULL)),
  UNIQUE (id, spool_id)
);
CREATE INDEX reservations_open ON reservations (spool_id) WHERE closed_at IS NULL;

-- A scale reading is the whole spool. A use is grams printed, stored as the amount,
-- so two uses can never overwrite each other. A use may draw on a reservation.
-- at is when it happened; entered_at is when it was logged.
CREATE TABLE readings (
  id INTEGER PRIMARY KEY,
  spool_id INTEGER NOT NULL REFERENCES spools (id),
  kind TEXT NOT NULL CHECK (kind IN ('scale', 'use')),
  gross_g REAL CHECK (gross_g > 0),
  used_g REAL CHECK (used_g > 0),
  reservation_id INTEGER,
  note TEXT,
  at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')) CHECK (at IS strftime('%Y-%m-%dT%H:%M:%SZ', at)),
  entered_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')) CHECK (entered_at IS strftime('%Y-%m-%dT%H:%M:%SZ', entered_at)),
  CHECK ((kind = 'scale') = (gross_g IS NOT NULL)),
  CHECK ((kind = 'use') = (used_g IS NOT NULL)),
  CHECK (reservation_id IS NULL OR kind = 'use'),
  FOREIGN KEY (reservation_id, spool_id) REFERENCES reservations (id, spool_id)
);
CREATE INDEX readings_spool ON readings (spool_id, kind, at);
CREATE INDEX readings_reservation ON readings (reservation_id) WHERE reservation_id IS NOT NULL;

CREATE TABLE swatches (
  id INTEGER PRIMARY KEY,
  spool_id INTEGER NOT NULL REFERENCES spools (id),
  hex TEXT CHECK (hex GLOB '#[0-9A-F][0-9A-F][0-9A-F][0-9A-F][0-9A-F][0-9A-F]'),
  td_mm REAL CHECK (td_mm >= 0),
  notes TEXT,
  made_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')) CHECK (made_at IS strftime('%Y-%m-%dT%H:%M:%SZ', made_at))
);
CREATE INDEX swatches_spool ON swatches (spool_id);

CREATE TABLE fit_tests (
  id INTEGER PRIMARY KEY,
  spool_id INTEGER NOT NULL REFERENCES spools (id),
  printer TEXT NOT NULL COLLATE NOCASE,
  nozzle_mm REAL NOT NULL DEFAULT 0.4,
  coupon_version TEXT NOT NULL,
  slide_clearance_mm REAL,
  press_clearance_mm REAL,
  shrink_x_pct REAL,
  shrink_y_pct REAL,
  max_overhang_deg REAL,
  max_bridge_mm REAL,
  snap_result TEXT CHECK (snap_result IN ('holds', 'loose', 'broke')),
  notes TEXT,
  tested_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')) CHECK (tested_at IS strftime('%Y-%m-%dT%H:%M:%SZ', tested_at))
);
CREATE INDEX fit_tests_spool ON fit_tests (spool_id, printer);

CREATE VIEW open_reservations AS
SELECT v.id AS reservation_id, v.project, v.spool_id, v.grams,
  MAX(0, v.grams - COALESCE((SELECT SUM(used_g) FROM readings u WHERE u.reservation_id = v.id), 0)) AS open_g
FROM reservations v WHERE v.closed_at IS NULL;

-- remaining_g is the best estimate. low and high show how far off it could be.
-- Uses dated before the last scale reading are already in that reading, so they are not subtracted.
CREATE VIEW spool_stock AS
WITH base AS (
  SELECT s.id AS spool_id, s.filament_id, p.name AS place, s.slot, h.name AS home, s.dried_at,
    r.gross_g AS scale_g, r.at AS scale_at,
    COALESCE((SELECT SUM(used_g) FROM readings u WHERE u.spool_id = s.id AND u.kind = 'use' AND (u.at, u.id) > (r.at, r.id)), 0) AS used_since_g,
    COALESCE(s.empty_g, t.empty_g) AS empty_g,
    COALESCE(s.empty_g, t.empty_low_g, t.empty_g) AS empty_low_g,
    COALESCE(s.empty_g, t.empty_high_g, t.empty_g) AS empty_high_g,
    CASE WHEN s.empty_g IS NOT NULL THEN 'this spool' ELSE t.empty_source END AS empty_source
  FROM spools s
  LEFT JOIN places p ON p.id = s.place_id
  LEFT JOIN places h ON h.id = s.home_id
  LEFT JOIN spool_types t ON t.id = s.spool_type_id
  LEFT JOIN readings r ON r.id = (SELECT id FROM readings x WHERE x.spool_id = s.id AND x.kind = 'scale' ORDER BY x.at DESC, x.id DESC LIMIT 1)
  WHERE s.finished_at IS NULL
)
SELECT spool_id, filament_id, place, slot, home, dried_at, scale_g, scale_at, used_since_g, empty_g, empty_source,
  ROUND(scale_g - used_since_g - empty_g, 1) AS remaining_g,
  ROUND(scale_g - used_since_g - empty_high_g, 1) AS remaining_low_g,
  ROUND(scale_g - used_since_g - empty_low_g, 1) AS remaining_high_g,
  COALESCE((SELECT SUM(open_g) FROM open_reservations o WHERE o.spool_id = base.spool_id), 0) AS reserved_g,
  CASE
    WHEN scale_g IS NULL THEN 'weigh it'
    WHEN empty_g IS NULL THEN 'empty weight unknown'
    WHEN scale_g - used_since_g < empty_g THEN 'below empty weight'
    WHEN COALESCE((SELECT SUM(open_g) FROM open_reservations o WHERE o.spool_id = base.spool_id), 0) > scale_g - used_since_g - empty_g THEN 'reserved more than is left'
  END AS problem,
  (SELECT hex FROM swatches w WHERE w.spool_id = base.spool_id AND hex IS NOT NULL ORDER BY id DESC LIMIT 1) AS swatch_hex,
  (SELECT td_mm FROM swatches w WHERE w.spool_id = base.spool_id AND td_mm IS NOT NULL ORDER BY id DESC LIMIT 1) AS swatch_td_mm
FROM base;

CREATE VIEW place_status AS
SELECT p.id AS place_id, p.name, p.kind, p.capacity, p.beads, p.beads_g, p.beads_days,
  (SELECT COUNT(*) FROM spools s WHERE s.place_id = p.id) AS spools_here,
  (SELECT COUNT(*) FROM spools s WHERE s.home_id = p.id AND s.finished_at IS NULL AND s.place_id IS NOT p.id) AS spools_away,
  b.at AS beads_changed_at,
  date(b.at, '+' || p.beads_days || ' days') AS beads_due,
  e.rh_pct AS last_rh_pct, e.at AS last_rh_at
FROM places p
LEFT JOIN place_events b ON b.id = (SELECT id FROM place_events x WHERE x.place_id = p.id AND x.kind = 'beads_changed' ORDER BY x.at DESC, x.id DESC LIMIT 1)
LEFT JOIN place_events e ON e.id = (SELECT id FROM place_events x WHERE x.place_id = p.id AND x.kind = 'humidity' ORDER BY x.at DESC, x.id DESC LIMIT 1)
WHERE p.retired_at IS NULL;

-- Rules that span tables. Each one aborts the whole batch.
CREATE TRIGGER spools_place_insert BEFORE INSERT ON spools WHEN NEW.place_id IS NOT NULL
BEGIN
  SELECT RAISE(ABORT, 'place is retired') WHERE (SELECT retired_at FROM places WHERE id = NEW.place_id) IS NOT NULL;
  SELECT RAISE(ABORT, 'place is full') WHERE (SELECT COUNT(*) FROM spools WHERE place_id = NEW.place_id) >= (SELECT capacity FROM places WHERE id = NEW.place_id);
END;

CREATE TRIGGER spools_place_update BEFORE UPDATE OF place_id ON spools WHEN NEW.place_id IS NOT NULL AND NEW.place_id IS NOT OLD.place_id
BEGIN
  SELECT RAISE(ABORT, 'place is retired') WHERE (SELECT retired_at FROM places WHERE id = NEW.place_id) IS NOT NULL;
  SELECT RAISE(ABORT, 'place is full') WHERE (SELECT COUNT(*) FROM spools WHERE place_id = NEW.place_id) >= (SELECT capacity FROM places WHERE id = NEW.place_id);
END;

CREATE TRIGGER places_shrink BEFORE UPDATE OF capacity, retired_at ON places
BEGIN
  SELECT RAISE(ABORT, 'more spools here than that') WHERE (SELECT COUNT(*) FROM spools WHERE place_id = OLD.id) > NEW.capacity;
  SELECT RAISE(ABORT, 'spools are still here') WHERE NEW.retired_at IS NOT NULL AND EXISTS (SELECT 1 FROM spools WHERE place_id = OLD.id);
END;

CREATE TRIGGER readings_check BEFORE INSERT ON readings
BEGIN
  SELECT RAISE(ABORT, 'spool is finished') WHERE (SELECT finished_at FROM spools WHERE id = NEW.spool_id) IS NOT NULL;
  SELECT RAISE(ABORT, 'lighter than the empty spool') WHERE NEW.gross_g < (SELECT COALESCE(s.empty_g, t.empty_low_g, t.empty_g) FROM spools s LEFT JOIN spool_types t ON t.id = s.spool_type_id WHERE s.id = NEW.spool_id);
  SELECT RAISE(ABORT, 'reservation is closed') WHERE (SELECT closed_at FROM reservations WHERE id = NEW.reservation_id) IS NOT NULL;
END;

CREATE TRIGGER reservations_check BEFORE INSERT ON reservations WHEN NEW.closed_at IS NULL
BEGIN
  SELECT RAISE(ABORT, 'not enough unreserved filament') WHERE NEW.grams > COALESCE((SELECT remaining_g - reserved_g FROM spool_stock WHERE spool_id = NEW.spool_id), 0);
END;

CREATE TRIGGER spools_finish AFTER UPDATE OF finished_at ON spools WHEN NEW.finished_at IS NOT NULL AND OLD.finished_at IS NULL
BEGIN
  UPDATE reservations SET closed_at = NEW.finished_at, closed_reason = 'spool finished' WHERE spool_id = NEW.id AND closed_at IS NULL;
END;

INSERT INTO places (name, kind, capacity) VALUES
  ('Shelf', 'shelf', NULL), ('Filament dryer', 'dryer', NULL), ('AMS', 'ams', NULL), ('Prusa XL', 'printer', 5), ('MK4S', 'printer', 1);
INSERT INTO spool_types (name, empty_g, empty_low_g, empty_high_g, empty_source, notes) VALUES
  ('MatterHackers Build', 212, NULL, NULL, 'published', 'MatterHackers knowledge base, 2020 spool'),
  ('MatterHackers Pro, 72 mm wide', 312, NULL, NULL, 'published', 'MatterHackers knowledge base, 2020 spool; a second Pro design exists'),
  ('Overture black plastic', 235, 235, 249, 'reported', 'Owner measurements'),
  ('Protopasta white plastic, 500 g', 160, NULL, NULL, 'label', 'Printed on the spool label');
