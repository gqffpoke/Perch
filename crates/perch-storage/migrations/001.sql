-- Do not edit after release; append a numbered migration.
CREATE TABLE folders(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  parent_id INTEGER REFERENCES folders ON DELETE RESTRICT,
  name TEXT NOT NULL CHECK(length(name)>0 AND instr(name,'/')=0),
  norm TEXT NOT NULL CHECK(length(norm)>0),
  sort_order INTEGER NOT NULL DEFAULT 0,
  CHECK(parent_id IS NULL OR parent_id<>id)
) STRICT;
CREATE UNIQUE INDEX folder_siblings ON folders(ifnull(parent_id,0),norm);
CREATE TRIGGER no_cycle BEFORE UPDATE OF parent_id ON folders WHEN NEW.parent_id IS NOT NULL BEGIN
  SELECT RAISE(ABORT,'Cyclic folder hierarchy') WHERE EXISTS(
    WITH RECURSIVE parents(id) AS (SELECT NEW.parent_id UNION SELECT parent_id FROM folders JOIN parents ON folders.id=parents.id)
    SELECT 1 FROM parents WHERE id=NEW.id
  );
END;
CREATE VIEW folder_paths AS WITH RECURSIVE tree(id,path) AS (
  SELECT id,name FROM folders WHERE parent_id IS NULL UNION ALL
  SELECT f.id,t.path||'/'||f.name FROM folders f JOIN tree t ON f.parent_id=t.id
) SELECT * FROM tree;

CREATE TABLE feeds(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  url TEXT NOT NULL,
  title TEXT NOT NULL,
  folder_id INTEGER REFERENCES folders ON DELETE RESTRICT,
  auth TEXT CHECK(auth IS NULL OR length(auth)>0),
  paused INTEGER NOT NULL CHECK(paused IN (0,1)),
  archived INTEGER NOT NULL CHECK(archived IN (0,1)),
  pinned INTEGER NOT NULL CHECK(pinned IN (0,1)),
  etag TEXT, last_modified TEXT,
  next_fetch INTEGER NOT NULL,
  last_fetch INTEGER,
  failures INTEGER NOT NULL CHECK(failures>=0),
  settings TEXT NOT NULL CHECK(json_valid(settings)),
  tags TEXT NOT NULL CHECK(json_valid(tags))
) STRICT;
CREATE UNIQUE INDEX feed_identity ON feeds(url,ifnull(auth,''));
CREATE INDEX due_feeds ON feeds(next_fetch) WHERE paused=0 AND archived=0;
CREATE INDEX folder_feeds ON feeds(folder_id);
CREATE TABLE fetch_history(
  id INTEGER PRIMARY KEY AUTOINCREMENT, feed_id INTEGER NOT NULL REFERENCES feeds ON DELETE CASCADE,
  at INTEGER NOT NULL, status TEXT NOT NULL, elapsed_ms INTEGER NOT NULL, bytes INTEGER NOT NULL,
  added INTEGER NOT NULL, updated INTEGER NOT NULL, reason TEXT NOT NULL
) STRICT;
CREATE INDEX recent_fetches ON fetch_history(feed_id,id DESC);

CREATE TABLE articles(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  representative INTEGER,
  chosen INTEGER NOT NULL DEFAULT 0 CHECK(chosen IN (0,1)),
  fetched INTEGER NOT NULL, updated INTEGER NOT NULL,
  revision INTEGER NOT NULL DEFAULT 1 CHECK(revision>0),
  FOREIGN KEY(id,representative) REFERENCES feed_entries(article_id,id) DEFERRABLE INITIALLY DEFERRED
) STRICT;
CREATE INDEX timeline ON articles(fetched DESC,id DESC);
CREATE INDEX modified ON articles(updated DESC,id DESC);
CREATE TABLE feed_entries(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  article_id INTEGER NOT NULL REFERENCES articles ON DELETE CASCADE,
  feed_id INTEGER NOT NULL REFERENCES feeds ON DELETE CASCADE,
  identity BLOB NOT NULL, external_id TEXT,
  title TEXT NOT NULL, url TEXT NOT NULL, canonical_url TEXT, author TEXT NOT NULL,
  published INTEGER, content_hash BLOB NOT NULL, quality INTEGER NOT NULL,
  isolated INTEGER NOT NULL DEFAULT 0 CHECK(isolated IN (0,1)),
  UNIQUE(feed_id,identity), UNIQUE(article_id,id)
) STRICT;
CREATE INDEX source_articles ON feed_entries(feed_id,article_id);
CREATE INDEX canonical_entries ON feed_entries(canonical_url) WHERE canonical_url IS NOT NULL AND isolated=0;
CREATE INDEX entry_dates ON feed_entries(published DESC);
CREATE TABLE entry_contents(
  entry_id INTEGER PRIMARY KEY REFERENCES feed_entries ON DELETE CASCADE,
  summary TEXT NOT NULL, body TEXT NOT NULL, attachments TEXT NOT NULL CHECK(json_valid(attachments))
) STRICT;
CREATE TABLE article_states(
  article_id INTEGER PRIMARY KEY REFERENCES articles ON DELETE CASCADE,
  read_at INTEGER, starred INTEGER NOT NULL DEFAULT 0 CHECK(starred IN (0,1)),
  read_later INTEGER NOT NULL DEFAULT 0 CHECK(read_later IN (0,1)),
  hidden INTEGER NOT NULL DEFAULT 0 CHECK(hidden IN (0,1)),
  acknowledged INTEGER NOT NULL DEFAULT 1, score INTEGER NOT NULL DEFAULT 0,
  manual_read INTEGER, manual_star INTEGER, manual_later INTEGER, manual_hide INTEGER,
  matched TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(matched))
) STRICT;
CREATE INDEX unread_articles ON article_states(article_id DESC) WHERE read_at IS NULL AND hidden=0;
CREATE INDEX starred_articles ON article_states(article_id DESC) WHERE starred=1;
CREATE INDEX later_articles ON article_states(article_id DESC) WHERE read_later=1;
CREATE INDEX hidden_articles ON article_states(article_id DESC) WHERE hidden=1;
CREATE INDEX by_score ON article_states(score DESC);
CREATE TABLE article_tags(
  article_id INTEGER NOT NULL REFERENCES articles ON DELETE CASCADE,
  name TEXT NOT NULL, automatic INTEGER NOT NULL DEFAULT 0, manual INTEGER,
  PRIMARY KEY(article_id,name)
) WITHOUT ROWID, STRICT;
CREATE INDEX by_tag ON article_tags(name,article_id);
CREATE TABLE tags(
  name TEXT PRIMARY KEY, color TEXT, description TEXT NOT NULL DEFAULT ''
) STRICT;
CREATE TABLE entry_tombstones(
  feed_id INTEGER NOT NULL REFERENCES feeds ON DELETE CASCADE, identity BLOB NOT NULL,
  deleted INTEGER NOT NULL, reason TEXT NOT NULL, PRIMARY KEY(feed_id,identity)
) WITHOUT ROWID, STRICT;
CREATE TABLE notification_history(
  id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL, article_id INTEGER NOT NULL REFERENCES articles ON DELETE CASCADE,
  reason TEXT NOT NULL, result TEXT NOT NULL
) STRICT;
CREATE INDEX recent_notifications ON notification_history(at DESC);
CREATE TABLE operations(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  kind TEXT NOT NULL, applied INTEGER NOT NULL DEFAULT 1,
  bytes INTEGER NOT NULL DEFAULT 0
) STRICT;
-- Per-field deltas remain compact for million-row operations, with JSON patches for compound changes.
CREATE TABLE deltas(
  op INTEGER NOT NULL REFERENCES operations ON DELETE CASCADE,
  article_id INTEGER NOT NULL, old_value ANY, new_value ANY, old_override INTEGER,new_override INTEGER,
  PRIMARY KEY(op,article_id)
) WITHOUT ROWID, STRICT;
CREATE TABLE profile_files(
  name TEXT PRIMARY KEY, contents TEXT NOT NULL
) STRICT;
