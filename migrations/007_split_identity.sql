-- Opt-in, fresh-install split database bootstrap. No changes to Casdoor's user.
-- Existing populated installations must migrate their identity map explicitly.
CREATE TABLE public.privchat_directory_inbox (
    event_id uuid PRIMARY KEY,
    applied_at timestamptz NOT NULL DEFAULT now()
);

CREATE FUNCTION public.privchat_identity_after() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog,public AS $$
BEGIN
    IF TG_OP='DELETE' THEN
        PERFORM pg_notify('privchat_user_changed',OLD.user_id::text);
        RETURN OLD;
    END IF;
    IF TG_OP='INSERT' OR NEW.sync_version IS DISTINCT FROM OLD.sync_version THEN
        PERFORM pg_notify('privchat_user_changed',NEW.user_id::text);
    END IF;
    IF (NEW.is_forbidden OR NEW.is_deleted) AND
       (TG_OP='INSERT' OR NOT (OLD.is_forbidden OR OLD.is_deleted)) THEN
        UPDATE public.privchat_devices SET session_state=3,session_version=session_version+1
        WHERE user_id=NEW.user_id;
        UPDATE public.privchat_refresh_tokens SET revoked_at=public.now_millis()
        WHERE user_id=NEW.user_id AND revoked_at IS NULL;
    END IF;
    RETURN NEW;
END $$;

CREATE PROCEDURE public.privchat_enable_split_directory()
LANGUAGE plpgsql SET search_path=pg_catalog,public AS $$
DECLARE fk record;
BEGIN
    IF to_regclass('public."user"') IS NOT NULL THEN
        RAISE EXCEPTION 'user already exists; do not run fresh split bootstrap on an existing directory';
    END IF;
    LOCK TABLE public.privchat_users IN ACCESS EXCLUSIVE MODE;
    IF EXISTS(SELECT 1 FROM public.privchat_users) THEN
        RAISE EXCEPTION 'Existing users require an explicitly reviewed identity migration';
    END IF;
    -- This table is an IM identity and disposable profile projection, NOT the
    -- Casdoor account authority. Never store credentials here.
    CREATE TABLE public."user" (
        user_id bigint PRIMARY KEY DEFAULT nextval('public.casdoor_user_id_seq'),
        owner varchar(100) NOT NULL,
        id varchar(100) NOT NULL CHECK(id<>''),
        name varchar(255) NOT NULL,
        phone varchar(100),email varchar(255),display_name varchar(128),avatar text,
        is_forbidden boolean NOT NULL DEFAULT false,is_deleted boolean NOT NULL DEFAULT false,
        created_time varchar(100),updated_time varchar(100),last_signin_time varchar(100),
        user_type smallint NOT NULL DEFAULT 0 CHECK(user_type BETWEEN 0 AND 3),
        privacy_settings jsonb NOT NULL DEFAULT '{}',
        sync_version bigint NOT NULL DEFAULT nextval('public.privchat_user_entity_sync_version_seq'),
        business_system_id varchar(64),qr_key varchar(64) NOT NULL DEFAULT gen_random_uuid()::text,
        UNIQUE(owner,id),UNIQUE(qr_key),CHECK(user_id>0)
    );
    COMMENT ON TABLE public."user" IS 'privchat split identity v1: owner/id reference remote Casdoor; native profile fields are a rebuildable projection';
    CREATE INDEX ix_privchat_identity_name ON public."user"(lower(name));
    CREATE INDEX ix_privchat_identity_sync ON public."user"(sync_version);
    FOR fk IN SELECT conrelid::regclass AS relation,conname,pg_get_constraintdef(oid) AS definition
        FROM pg_constraint WHERE contype='f' AND confrelid='public.privchat_users'::regclass AND conparentid=0
    LOOP
        EXECUTE format('ALTER TABLE %s DROP CONSTRAINT %I',fk.relation,fk.conname);
        EXECUTE format('ALTER TABLE %s ADD CONSTRAINT %I %s',fk.relation,fk.conname,
            regexp_replace(fk.definition,'REFERENCES (public\.)?privchat_users','REFERENCES public."user"'));
    END LOOP;
    DROP TABLE public.privchat_users;
    DROP SEQUENCE IF EXISTS public.privchat_users_user_id_seq;
    CREATE TRIGGER privchat_identity_before BEFORE INSERT OR UPDATE ON public."user"
        FOR EACH ROW EXECUTE FUNCTION public.privchat_casdoor_user_before();
    CREATE TRIGGER privchat_identity_after AFTER INSERT OR UPDATE OR DELETE ON public."user"
        FOR EACH ROW EXECUTE FUNCTION public.privchat_identity_after();
END $$;
