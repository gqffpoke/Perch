-- Contentless tables store only postings. Candidate matches are always rechecked in Rust.
CREATE VIRTUAL TABLE article_search USING fts5(
  grams, tokenize='trigram case_sensitive 1', detail=none, content='', contentless_delete=1
);
CREATE VIRTUAL TABLE short_search USING fts5(
  grams, tokenize='ascii', detail=none, content='', contentless_delete=1
);
CREATE TRIGGER remove_search AFTER DELETE ON feed_entries BEGIN
  DELETE FROM article_search WHERE rowid=OLD.id;
  DELETE FROM short_search WHERE rowid=OLD.id;
END;
