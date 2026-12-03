-- Run explicitly in the CASDOOR database after Casdoor initializes its native
-- user table. No user_id or other IM columns are required or added to that table.
-- One outbox consumer group per PrivChat business database; this installation
-- supports one business database, with any number of PrivChat server nodes.
CREATE SCHEMA IF NOT EXISTS privchat_integration;
CREATE TABLE IF NOT EXISTS privchat_integration.directory_events (
    event_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    owner text NOT NULL,subject text NOT NULL,
    revoke_sessions boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS directory_events_created ON privchat_integration.directory_events(created_at);

CREATE OR REPLACE FUNCTION privchat_integration.capture_user_change() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE before_row jsonb; after_row jsonb; revoke boolean;
BEGIN
    IF TG_OP<>'INSERT' THEN before_row:=to_jsonb(OLD); END IF;
    IF TG_OP<>'DELETE' THEN after_row:=to_jsonb(NEW); END IF;
    -- Do not retain passwords, password hashes or profile payloads in the queue.
    revoke := TG_OP='DELETE' OR
        (TG_OP='UPDATE' AND (
            ROW(before_row->>'owner',before_row->>'id',before_row->>'password',before_row->>'password_salt',before_row->>'password_type')
            IS DISTINCT FROM
            ROW(after_row->>'owner',after_row->>'id',after_row->>'password',after_row->>'password_salt',after_row->>'password_type')
            OR (NOT COALESCE((before_row->>'is_forbidden')::boolean,false) AND COALESCE((after_row->>'is_forbidden')::boolean,false))
            OR (NOT COALESCE((before_row->>'is_deleted')::boolean,false) AND COALESCE((after_row->>'is_deleted')::boolean,false))));
    -- Emit the old identity too when Casdoor changes its identity columns.
    IF TG_OP='DELETE' OR (TG_OP='UPDATE' AND
       ROW(before_row->>'owner',before_row->>'id') IS DISTINCT FROM ROW(after_row->>'owner',after_row->>'id')) THEN
        IF COALESCE(before_row->>'id','')<>'' THEN
            INSERT INTO privchat_integration.directory_events(owner,subject,revoke_sessions)
                VALUES(before_row->>'owner',before_row->>'id',true);
        END IF;
    END IF;
    IF TG_OP<>'DELETE' AND COALESCE(after_row->>'id','')<>'' AND
       (TG_OP='INSERT' OR revoke OR
        (before_row - ARRAY['last_signin_time','last_signin_ip','is_online','updated_time']) IS DISTINCT FROM
        (after_row - ARRAY['last_signin_time','last_signin_ip','is_online','updated_time'])) THEN
        INSERT INTO privchat_integration.directory_events(owner,subject,revoke_sessions)
            VALUES(after_row->>'owner',after_row->>'id',revoke);
    END IF;
    RETURN NULL;
END $$;

CREATE OR REPLACE PROCEDURE privchat_integration.install_directory(target regclass)
LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS(SELECT 1 FROM pg_class WHERE oid=target AND relkind='r' AND relname='user') THEN
        RAISE EXCEPTION 'Expected native Casdoor physical user table';
    END IF;
    -- Lock closes the gap between installing capture and taking the initial snapshot.
    EXECUTE format('LOCK TABLE %s IN SHARE ROW EXCLUSIVE MODE',target);
    -- Enforce uniqueness of usable native subjects without adding IM columns.
    EXECUTE format('CREATE UNIQUE INDEX IF NOT EXISTS ux_privchat_casdoor_subject ON %s(owner,id) WHERE id IS NOT NULL AND id<>''''',target);
    EXECUTE format('DROP TRIGGER IF EXISTS privchat_directory_capture ON %s',target);
    EXECUTE format('CREATE TRIGGER privchat_directory_capture AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION privchat_integration.capture_user_change()',target);
    EXECUTE format('INSERT INTO privchat_integration.directory_events(owner,subject) SELECT owner,id FROM %s WHERE id IS NOT NULL AND id<>''''',target);
END $$;
