-- Several copies of the service at once, sharing every open doc. This only adds: a copy of the version before it
-- keeps working next to it.

-- `seq` already numbers a doc's text. These two number the rest, so that a copy sees with one look at the row what
-- it has missed: `event_seq` the newest row in doc_events, `access_version` the last change to who may open the doc.
alter table docs add column event_seq bigint not null default 0;
alter table docs add column access_version bigint not null default 0;

-- What happened to a doc besides its text (comments, its details), for whoever follows it. The text's own changes are
-- in doc_updates. Only the last ones are kept.
create table doc_events (
    doc_id text not null references docs (id) on delete cascade,
    n bigint not null,
    event jsonb not null,
    at timestamptz not null default now(),
    primary key (doc_id, n)
);
create index doc_events_at on doc_events (at);

-- Docs whose newest text isn't in the search index yet. Whoever takes a row moves `due_at` on, so that a doc whose
-- copy stopped is indexed by another one.
create table doc_index_due (
    doc_id text primary key references docs (id) on delete cascade,
    due_at timestamptz not null
);
create index doc_index_due_at on doc_index_due (due_at);

-- What follows is about connections that are open now. Postgres may lose it in a crash: unlogged tables are not in its
-- journal, and everybody connects again anyway.

-- The running copies, each with its last sign of life.
create unlogged table live_copies (
    copy text primary key,
    seen_at timestamptz not null default now()
);

-- Who has a doc open, and where their cursor is. `client` is the Yjs client that a connection shows itself as; the
-- row of the connection itself has the connection's own number there and no state.
create unlogged table live_presence (
    doc_id text not null,
    client bigint not null,
    copy text not null,
    conn bigint not null,
    account jsonb,
    account_uuid text,
    clock bigint not null default 0,
    state text,
    primary key (doc_id, client)
);
create index live_presence_copy on live_presence (copy);

-- Who asked for a ticket. `id` is a hash of the ticket's secret and `caller` is encrypted with a key made from that
-- secret, so this table alone opens nothing.
create unlogged table live_tickets (
    id text primary key,
    caller bytea not null,
    expires_at timestamptz not null
);
create index live_tickets_expires on live_tickets (expires_at);

-- Browsers that hear from Ting that a doc changed. The copy that has the browser's socket sends the hints; the binding
-- that the browser got over that socket is kept as a hash, and is what `caller` is encrypted with.
create unlogged table ting_receivers (
    session_id text primary key,
    binding text not null,
    copy text not null,
    created_at timestamptz not null default now()
);
create index ting_receivers_copy on ting_receivers (copy);
create unlogged table ting_watches (
    session_id text not null references ting_receivers (session_id) on delete cascade,
    doc_id text not null,
    revision bigint not null,
    caller bytea,
    gate_version bigint not null default 0,
    -- Empty once the browser stopped watching; the row stays so that an older request can't bring it back.
    expires_at timestamptz,
    primary key (session_id, doc_id)
);
