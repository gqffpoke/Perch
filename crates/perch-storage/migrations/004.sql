-- Keep derived normalized keys close to the representative article. Pure DDL
-- also runs in the archive schema comparator, without app-defined functions.
ALTER TABLE articles ADD COLUMN title_key TEXT NOT NULL DEFAULT '';
ALTER TABLE articles ADD COLUMN feed_key TEXT NOT NULL DEFAULT '';
CREATE INDEX order_title ON articles(title_key,id);
CREATE INDEX order_feed ON articles(feed_key,id);
CREATE INDEX representative_lookup ON articles(representative);
CREATE INDEX delivery_feed_cover ON feed_entries(article_id,feed_id);

-- Older releases permitted explicit archived selection even if a live
-- delivery existed. Restore the normal live-first representative invariant
-- before the application's one-time normalized key fill. Preserve intentional
-- preferences for stories that only have archived deliveries.
UPDATE articles AS a SET representative=(
    SELECT e.id FROM feed_entries e JOIN feeds f ON f.id=e.feed_id
    WHERE e.article_id=a.id AND f.archived=0
    ORDER BY coalesce(json_extract(f.settings,'$.priority'),0) DESC,e.quality DESC,e.id LIMIT 1
), chosen=0
WHERE a.id IN (
    SELECT a2.id FROM feeds archived
    CROSS JOIN feed_entries old ON old.feed_id=archived.id
    CROSS JOIN articles a2 ON a2.representative=old.id
    WHERE archived.archived=1 AND EXISTS (
        SELECT 1 FROM feed_entries live JOIN feeds f ON f.id=live.feed_id
        WHERE live.article_id=a2.id AND f.archived=0
    )
);

