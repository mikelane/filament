-- A box's capacity is a guide in 1 kg spools, because smaller and larger spools fit differently.
-- Printers, the AMS and dryers have real slots, so their capacity is still enforced.
DROP TRIGGER spools_place_insert;
DROP TRIGGER spools_place_update;
DROP TRIGGER places_shrink;

CREATE TRIGGER spools_place_insert BEFORE INSERT ON spools WHEN NEW.place_id IS NOT NULL
BEGIN
  SELECT RAISE(ABORT, 'place is retired') WHERE (SELECT retired_at FROM places WHERE id = NEW.place_id) IS NOT NULL;
  SELECT RAISE(ABORT, 'place is full') WHERE (SELECT COUNT(*) FROM spools WHERE place_id = NEW.place_id) >= (SELECT capacity FROM places WHERE id = NEW.place_id AND kind IN ('printer', 'ams', 'dryer'));
END;

CREATE TRIGGER spools_place_update BEFORE UPDATE OF place_id ON spools WHEN NEW.place_id IS NOT NULL AND NEW.place_id IS NOT OLD.place_id
BEGIN
  SELECT RAISE(ABORT, 'place is retired') WHERE (SELECT retired_at FROM places WHERE id = NEW.place_id) IS NOT NULL;
  SELECT RAISE(ABORT, 'place is full') WHERE (SELECT COUNT(*) FROM spools WHERE place_id = NEW.place_id) >= (SELECT capacity FROM places WHERE id = NEW.place_id AND kind IN ('printer', 'ams', 'dryer'));
END;

CREATE TRIGGER places_shrink BEFORE UPDATE OF capacity, retired_at ON places
BEGIN
  SELECT RAISE(ABORT, 'more spools here than that') WHERE NEW.kind IN ('printer', 'ams', 'dryer') AND (SELECT COUNT(*) FROM spools WHERE place_id = OLD.id) > NEW.capacity;
  SELECT RAISE(ABORT, 'spools are still here') WHERE NEW.retired_at IS NOT NULL AND EXISTS (SELECT 1 FROM spools WHERE place_id = OLD.id);
END;

UPDATE places SET capacity = 9, notes = 'AMS 3H on the H3C' WHERE name = 'AMS';
INSERT INTO places (name, kind, capacity, notes)
  WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5)
  SELECT 'PolyDryer ' || i, 'dryer', 1, 'Feeds the Prusa XL; holds a spool only while printing' FROM n;
INSERT INTO places (name, kind, capacity, notes)
  WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 24)
  SELECT 'Box ' || i, 'box', 4, 'Sterilite 20 qt; capacity is in 1 kg spools' FROM n;
