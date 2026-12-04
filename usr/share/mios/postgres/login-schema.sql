-- AI-hint: The tables of the login database all MiOS machines share: people, logins, programs and codes. Nothing else is in that database, and it sends no notifications.
-- AI-related: usr/share/mios/postgres/login-hba.conf, usr/lib/mios/agent-pipe/mios_pipe/shared_login.py, usr/lib/mios/agent-pipe/mios_pipe/auth.py, usr/libexec/mios/db/mios-people-merge.py
BEGIN;

CREATE TABLE account (
    name          text PRIMARY KEY CHECK (name ~ '^[a-z_][a-z0-9_-]{0,30}$'),
    kind          text NOT NULL DEFAULT 'user' CHECK (kind = 'user'),
    display       text,
    uid           integer UNIQUE CHECK (uid >= 1000),       -- the user number on every machine
    gid           integer,
    groups        text,
    is_admin      boolean NOT NULL DEFAULT false,
    os_targets    text NOT NULL DEFAULT 'none',             -- both | linux | windows | none
    -- A hash, or nothing. Nothing means a locked login; an empty or plain text can never be one.
    password_hash text CHECK (password_hash ~ '^\$[0-9a-z]+\$[A-Za-z0-9./$=,+-]+$'),
    enabled       boolean NOT NULL DEFAULT true,
    home_dir      text,
    shell         text,
    meta          jsonb,
    created_at    timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT the_owner_can_sign_in CHECK (uid IS DISTINCT FROM 1000 OR (enabled AND is_admin AND password_hash IS NOT NULL))
);

-- As in schema-init.sql, where the Portal's agent explains them. tests/test-shared-login.py compares the two.
CREATE TABLE portal_client (
    client_id     text PRIMARY KEY,
    redirect_uris text NOT NULL,
    created       double precision NOT NULL,
    allowed       integer NOT NULL
);
CREATE TABLE portal_code (
    code_hash    text PRIMARY KEY,
    client_id    text NOT NULL,
    redirect_uri text NOT NULL,
    resource     text NOT NULL,
    challenge    text NOT NULL,
    login        text NOT NULL,
    expires      double precision NOT NULL
);
CREATE TABLE portal_session (
    id       text PRIMARY KEY,
    login    text NOT NULL,
    host     text NOT NULL,
    username text NOT NULL,
    password text NOT NULL,
    expires  double precision NOT NULL
);

-- Each machine signs in as itself: CREATE ROLE "<machine>" LOGIN IN ROLE portal
-- It reads the people and never changes them. People are switched off, not deleted, so nobody gets an old user number.
CREATE ROLE portal NOLOGIN;
GRANT SELECT ON account TO portal;
GRANT SELECT, INSERT, UPDATE, DELETE ON portal_client, portal_code, portal_session TO portal;

COMMIT;
