-- What several copies of the backend need to share the work. Only additions: the version before this one
-- runs on with them.

-- An email one copy is sending right now is left alone by the others until this moment. If that copy
-- stops, the email is due again.
alter table email_outbox add column next_at timestamptz not null default now();

-- Files of docs that were deleted for good, written down in the same step, until they are gone from the
-- file storage too.
create table files_to_delete (
    path text primary key,
    next_at timestamptz not null default now()
);

-- Things only one copy may do at a time (see crates/write-api/src/timed.rs). A row that ran out counts as
-- not there.
create table leases (
    name text primary key,
    holder text not null,
    until timestamptz not null
);
