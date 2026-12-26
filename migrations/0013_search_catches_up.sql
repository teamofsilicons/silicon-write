-- The number of the last change that search knows. Search follows a moment after a change; a doc where the two
-- numbers differ when the service starts was changed just before it ended, and is indexed then.
alter table docs add column indexed_seq bigint not null default 0;
-- Search knows the docs that are there already.
update docs set indexed_seq = seq;
