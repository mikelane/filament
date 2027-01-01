-- Sealed rolls. sealed_g is the net weight on the label of a roll that was added unopened.
-- Until its first scale reading, what's left is sealed_g less what was used.
-- After that, the scale is right. If nobody knows the empty weight, the first reading gives an estimate:
-- what it weighed, less the filament that was on it then.
ALTER TABLE spools ADD COLUMN sealed_g REAL CHECK (sealed_g > 0);

DROP VIEW spool_stock;
CREATE VIEW spool_stock AS
WITH base AS (
  SELECT s.id AS spool_id, s.filament_id, p.name AS place, s.slot, h.name AS home, s.dried_at, s.sealed_g,
    s.sealed_g IS NOT NULL AND NOT EXISTS (SELECT 1 FROM readings x WHERE x.spool_id = s.id) AS sealed,
    r.gross_g AS scale_g, r.at AS scale_at,
    COALESCE((SELECT SUM(used_g) FROM readings u WHERE u.spool_id = s.id AND u.kind = 'use' AND (r.id IS NULL OR (u.at, u.id) > (r.at, r.id))), 0) AS used_since_g,
    s.empty_g AS own_g, t.empty_g AS type_g, t.empty_low_g AS type_low_g, t.empty_high_g AS type_high_g, t.empty_source AS type_source,
    (SELECT f.gross_g - s.sealed_g + COALESCE((SELECT SUM(used_g) FROM readings u WHERE u.spool_id = s.id AND u.kind = 'use' AND (u.at, u.id) < (f.at, f.id)), 0)
     FROM readings f WHERE f.spool_id = s.id AND f.kind = 'scale' ORDER BY f.at, f.id LIMIT 1) AS guess_g
  FROM spools s
  LEFT JOIN places p ON p.id = s.place_id
  LEFT JOIN places h ON h.id = s.home_id
  LEFT JOIN spool_types t ON t.id = s.spool_type_id
  LEFT JOIN readings r ON r.id = (SELECT id FROM readings x WHERE x.spool_id = s.id AND x.kind = 'scale' ORDER BY x.at DESC, x.id DESC LIMIT 1)
  WHERE s.finished_at IS NULL
), weights AS (
  SELECT *,
    COALESCE(own_g, type_g, CASE WHEN guess_g > 0 THEN guess_g END) AS empty_g,
    COALESCE(own_g, type_low_g, type_g, CASE WHEN guess_g > 0 THEN guess_g END) AS empty_low_g,
    COALESCE(own_g, type_high_g, type_g, CASE WHEN guess_g > 0 THEN guess_g END) AS empty_high_g,
    CASE
      WHEN scale_g IS NULL AND sealed_g IS NOT NULL THEN NULL
      WHEN own_g IS NOT NULL THEN 'this spool'
      WHEN type_g IS NULL AND guess_g > 0 THEN 'estimated'
      ELSE type_source
    END AS empty_source
  FROM base
), amounts AS (
  SELECT *,
    CASE WHEN scale_g IS NULL THEN sealed_g ELSE scale_g - empty_g END - used_since_g AS left_g,
    CASE WHEN scale_g IS NULL THEN sealed_g ELSE scale_g - empty_high_g END - used_since_g AS left_low_g,
    CASE WHEN scale_g IS NULL THEN sealed_g ELSE scale_g - empty_low_g END - used_since_g AS left_high_g,
    COALESCE((SELECT SUM(open_g) FROM open_reservations o WHERE o.spool_id = weights.spool_id), 0) AS reserved_g
  FROM weights
)
SELECT spool_id, filament_id, place, slot, home, dried_at, sealed, scale_g, scale_at, used_since_g, empty_g, empty_source,
  ROUND(left_g, 1) AS remaining_g,
  ROUND(left_low_g, 1) AS remaining_low_g,
  ROUND(left_high_g, 1) AS remaining_high_g,
  reserved_g,
  CASE
    WHEN scale_g IS NULL AND sealed_g IS NULL THEN 'weigh it'
    WHEN left_g IS NULL THEN 'empty weight unknown'
    WHEN left_g < 0 AND scale_g IS NULL THEN 'used more than the label said'
    WHEN left_g < 0 THEN 'below empty weight'
    WHEN reserved_g > left_g THEN 'reserved more than is left'
  END AS problem,
  (SELECT hex FROM swatches w WHERE w.spool_id = amounts.spool_id AND hex IS NOT NULL ORDER BY id DESC LIMIT 1) AS swatch_hex,
  (SELECT td_mm FROM swatches w WHERE w.spool_id = amounts.spool_id AND td_mm IS NOT NULL ORDER BY id DESC LIMIT 1) AS swatch_td_mm
FROM amounts;
