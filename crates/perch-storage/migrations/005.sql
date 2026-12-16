-- A delayed read must not overwrite an intervening unread, even if the
-- article is unread again and both writes share the same UTC millisecond.
-- Epochs are local to the logical article; they are not revision receipts,
-- timestamps or Undo fields. The constant default needs no article backfill.
ALTER TABLE article_states ADD COLUMN read_epoch INTEGER NOT NULL DEFAULT 0;

CREATE TRIGGER invalidate_dwell_state AFTER UPDATE OF read_at,manual_read,hidden ON article_states
WHEN OLD.read_at IS NOT NEW.read_at OR OLD.manual_read IS NOT NEW.manual_read
  OR OLD.hidden IS NOT NEW.hidden
BEGIN
  UPDATE article_states SET read_epoch=read_epoch+1 WHERE article_id=NEW.article_id;
END;

-- Initial representative assignment happens before a new article is visible.
CREATE TRIGGER invalidate_dwell_article AFTER UPDATE OF revision,representative ON articles
WHEN OLD.revision<>NEW.revision
  OR (OLD.representative IS NOT NULL AND OLD.representative IS NOT NEW.representative)
BEGIN
  UPDATE article_states SET read_epoch=read_epoch+1 WHERE article_id=NEW.id;
END;

-- A frozen search may show a matching delivery other than the representative.
-- Splitting or dropping that delivery also invalidates the old selection.
CREATE TRIGGER invalidate_dwell_split AFTER UPDATE OF article_id ON feed_entries
WHEN OLD.article_id<>NEW.article_id
BEGIN
  UPDATE article_states SET read_epoch=read_epoch+1 WHERE article_id=OLD.article_id;
END;
CREATE TRIGGER invalidate_dwell_delivery AFTER DELETE ON feed_entries
BEGIN
  UPDATE article_states SET read_epoch=read_epoch+1 WHERE article_id=OLD.article_id;
END;
