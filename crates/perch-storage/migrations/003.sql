-- Preserve keyset direction even when every article has the same score.
DROP INDEX by_score;
CREATE INDEX by_score ON article_states(score DESC,article_id DESC);
