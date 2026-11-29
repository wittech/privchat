-- Installing this migration is non-destructive. The cutover is an explicit CALL
-- after provisioning Casdoor accounts and reviewing the complete identity map.
-- Existing baseline files remain immutable.

CREATE SEQUENCE IF NOT EXISTS public.casdoor_user_id_seq AS bigint START WITH 100000000;

CREATE FUNCTION public.privchat_casdoor_millis(value text) RETURNS bigint
LANGUAGE plpgsql IMMUTABLE STRICT AS $$
BEGIN
    IF value = '' THEN RETURN NULL; END IF;
    -- A mandatory numeric timezone makes this independent of session TimeZone
    -- and DateStyle, so expression indexes are safe.
    IF value !~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}([.][0-9]+)?(Z|[+-][0-9]{2}:[0-9]{2})$' THEN
        RAISE EXCEPTION 'Invalid Casdoor RFC3339 timestamp' USING ERRCODE='22007';
    END IF;
    RETURN (extract(epoch FROM value::timestamptz) * 1000)::bigint;
END
$$;

CREATE FUNCTION public.privchat_casdoor_time(value bigint) RETURNS text
LANGUAGE sql STABLE STRICT AS $$
    SELECT to_char(to_timestamp(value / 1000.0) AT TIME ZONE 'UTC',
                   'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"')
$$;

CREATE FUNCTION public.privchat_casdoor_user_before() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, public AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NEW.user_id IS NULL OR NEW.user_id = 0 THEN
            NEW.user_id := nextval('public.casdoor_user_id_seq');
        END IF;
        NEW.qr_key := COALESCE(NULLIF(NEW.qr_key, ''), gen_random_uuid()::text);
        NEW.privacy_settings := COALESCE(NEW.privacy_settings, '{}'::jsonb);
    ELSE
        -- ORM AllCols and identity edits must not replace a numeric chat identity.
        IF NEW.user_id IS DISTINCT FROM OLD.user_id THEN
            RAISE EXCEPTION 'Casdoor user_id is immutable' USING ERRCODE='23514';
        END IF;
        -- Old Casdoor clients omit extension fields. The Go patch preserves them;
        -- the database also refuses destructive zero/default overwrites.
        IF NEW.qr_key IS NULL OR NEW.qr_key = '' THEN NEW.qr_key := OLD.qr_key; END IF;
        NEW.privacy_settings := COALESCE(NEW.privacy_settings, OLD.privacy_settings);
    END IF;
    IF NEW.user_id <= 0 OR NEW.user_type NOT BETWEEN 0 AND 3 THEN
        RAISE EXCEPTION 'Invalid IM user identity or type' USING ERRCODE='23514';
    END IF;
    -- Sign-in bookkeeping must not fan out a profile sync to all contacts.
    IF TG_OP = 'INSERT' OR
       ROW(NEW.owner,NEW.id,NEW.name,NEW.phone,NEW.email,NEW.display_name,NEW.avatar,NEW.user_type,
           NEW.privacy_settings,NEW.created_time,NEW.business_system_id,NEW.qr_key,NEW.is_forbidden,NEW.is_deleted)
       IS DISTINCT FROM
       ROW(OLD.owner,OLD.id,OLD.name,OLD.phone,OLD.email,OLD.display_name,OLD.avatar,OLD.user_type,
           OLD.privacy_settings,OLD.created_time,OLD.business_system_id,OLD.qr_key,OLD.is_forbidden,OLD.is_deleted) THEN
        NEW.sync_version := nextval('public.privchat_user_entity_sync_version_seq');
    ELSE
        NEW.sync_version := OLD.sync_version;
    END IF;
    RETURN NEW;
END $$;

CREATE FUNCTION public.privchat_casdoor_user_after() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, public AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        PERFORM pg_notify('privchat_user_changed', OLD.user_id::text);
        RETURN OLD;
    END IF;
    IF TG_OP = 'INSERT' OR NEW.sync_version IS DISTINCT FROM OLD.sync_version OR
       ROW(NEW.owner,NEW.id,NEW.password,NEW.password_salt,NEW.password_type) IS DISTINCT FROM
       ROW(OLD.owner,OLD.id,OLD.password,OLD.password_salt,OLD.password_type) THEN
        PERFORM pg_notify('privchat_user_changed', NEW.user_id::text);
    END IF;
    -- Disable atomically; re-enabling the account never revives old devices/tokens.
    IF ((NEW.is_forbidden OR NEW.is_deleted) AND
        (TG_OP = 'INSERT' OR NOT (COALESCE(OLD.is_forbidden,false) OR COALESCE(OLD.is_deleted,false))))
       OR (TG_OP = 'UPDATE' AND ROW(NEW.owner,NEW.id,NEW.password,NEW.password_salt,NEW.password_type) IS DISTINCT FROM
           ROW(OLD.owner,OLD.id,OLD.password,OLD.password_salt,OLD.password_type)) THEN
        UPDATE public.privchat_devices SET session_state=3, session_version=session_version+1
        WHERE user_id=NEW.user_id;
        UPDATE public.privchat_refresh_tokens SET revoked_at=public.now_millis()
        WHERE user_id=NEW.user_id AND revoked_at IS NULL;
    END IF;
    RETURN NEW;
END $$;

CREATE PROCEDURE public.privchat_merge_casdoor_users(target regclass, identity_map jsonb)
LANGUAGE plpgsql SET search_path = pg_catalog, public AS $$
DECLARE
    fk record;
    max_id bigint;
    max_version bigint;
BEGIN
    IF NOT EXISTS(SELECT 1 FROM pg_class WHERE oid=to_regclass('public.privchat_users') AND relkind='r') THEN
        RAISE EXCEPTION 'privchat_users must be the original table; cutover already applied?';
    END IF;
    IF target = 'public.privchat_users'::regclass OR
       NOT EXISTS(SELECT 1 FROM pg_class WHERE oid=target AND relkind='r' AND relname='user') THEN
        RAISE EXCEPTION 'target must be a Casdoor user table';
    END IF;
    -- Both applications must be stopped. Locks also prevent writes during validation.
    LOCK TABLE public.privchat_users IN ACCESS EXCLUSIVE MODE;
    EXECUTE format('LOCK TABLE %s IN ACCESS EXCLUSIVE MODE', target);
    CREATE TEMP TABLE privchat_identity_map (
        user_id bigint PRIMARY KEY, owner text NOT NULL, name text NOT NULL,
        UNIQUE(owner,name)
    ) ON COMMIT DROP;
    INSERT INTO pg_temp.privchat_identity_map SELECT * FROM jsonb_to_recordset(identity_map)
        AS x(user_id bigint, owner text, name text);
    IF EXISTS(SELECT 1 FROM public.privchat_users u FULL JOIN pg_temp.privchat_identity_map m USING(user_id)
              WHERE u.user_id IS NULL OR m.user_id IS NULL) THEN
        RAISE EXCEPTION 'Identity map must cover exactly all old users, including system/bot/assistant accounts';
    END IF;
    EXECUTE format('ALTER TABLE %s
        ADD COLUMN IF NOT EXISTS user_id bigint,
        ADD COLUMN IF NOT EXISTS user_type smallint DEFAULT 0,
        ADD COLUMN IF NOT EXISTS privacy_settings jsonb DEFAULT ''{}''::jsonb,
        ADD COLUMN IF NOT EXISTS sync_version bigint,
        ADD COLUMN IF NOT EXISTS business_system_id varchar(64),
        ADD COLUMN IF NOT EXISTS qr_key varchar(64)', target);
    EXECUTE format('SELECT count(*) FROM pg_temp.privchat_identity_map m
        LEFT JOIN %s u ON u.owner=m.owner AND u.name=m.name
        WHERE u.owner IS NULL OR (u.user_id IS NOT NULL AND u.user_id<>0 AND u.user_id<>m.user_id)', target)
        INTO max_id;
    IF max_id <> 0 THEN RAISE EXCEPTION 'Missing Casdoor account or conflicting numeric identity'; END IF;
    EXECUTE format('SELECT count(*) FROM %s u JOIN public.privchat_users old ON old.user_id=u.user_id
        WHERE NOT EXISTS(SELECT 1 FROM pg_temp.privchat_identity_map m
                         WHERE m.owner=u.owner AND m.name=u.name AND m.user_id=old.user_id)', target) INTO max_id;
    IF max_id <> 0 THEN RAISE EXCEPTION 'Casdoor numeric identity collides with legacy user_id'; END IF;
    -- Native Casdoor columns must accommodate all existing PrivChat metadata.
    -- Widen short varchar columns only; preserve already wider/text deployments.
    IF EXISTS(SELECT 1 FROM pg_attribute WHERE attrelid=target AND attname='email'
              AND atttypid='varchar'::regtype AND atttypmod BETWEEN 1 AND 258) THEN
        EXECUTE format('ALTER TABLE %s ALTER COLUMN email TYPE varchar(255)',target);
    END IF;
    IF EXISTS(SELECT 1 FROM pg_attribute WHERE attrelid=target AND attname='display_name'
              AND atttypid='varchar'::regtype AND atttypmod BETWEEN 1 AND 131) THEN
        EXECUTE format('ALTER TABLE %s ALTER COLUMN display_name TYPE varchar(128)',target);
    END IF;
    -- Casdoor's nonempty native profile values win. Fill missing native values
    -- from the explicitly mapped legacy row; never copy or convert passwords.
    EXECUTE format('UPDATE %s u SET user_id=old.user_id,user_type=COALESCE(old.user_type,0),
        privacy_settings=COALESCE(old.privacy_settings,''{}''::jsonb),sync_version=old.sync_version,
        business_system_id=old.business_system_id,qr_key=old.qr_key,
        phone=COALESCE(NULLIF(u.phone,''''),old.phone),
        email=COALESCE(NULLIF(u.email,''''),old.email),
        display_name=COALESCE(NULLIF(u.display_name,''''),old.display_name),
        avatar=COALESCE(NULLIF(u.avatar,''''),old.avatar_url),
        created_time=COALESCE(NULLIF(u.created_time,''''),public.privchat_casdoor_time(old.created_at)),
        updated_time=COALESCE(NULLIF(u.updated_time,''''),public.privchat_casdoor_time(old.updated_at)),
        last_signin_time=COALESCE(NULLIF(u.last_signin_time,''''),public.privchat_casdoor_time(old.last_active_at)),
        is_forbidden=COALESCE(u.is_forbidden,false) OR old.status=2,
        is_deleted=COALESCE(u.is_deleted,false) OR old.status=3
        FROM public.privchat_users old JOIN pg_temp.privchat_identity_map m USING(user_id)
        WHERE u.owner=m.owner AND u.name=m.name', target);
    ALTER SEQUENCE public.privchat_users_user_id_seq OWNED BY NONE;
    EXECUTE format('SELECT greatest(99,COALESCE(max(user_id),0),
        (SELECT last_value FROM public.privchat_users_user_id_seq),
        (SELECT last_value FROM public.casdoor_user_id_seq)) FROM %s',target) INTO max_id;
    PERFORM setval('public.casdoor_user_id_seq',max_id,true);
    EXECUTE format('UPDATE %s SET user_id=nextval(''public.casdoor_user_id_seq'')
        WHERE user_id IS NULL OR user_id=0', target);
    EXECUTE format('SELECT greatest(COALESCE(max(sync_version),0),
        (SELECT last_value FROM public.privchat_user_entity_sync_version_seq)) FROM %s',target) INTO max_version;
    PERFORM setval('public.privchat_user_entity_sync_version_seq',greatest(max_version,1),true);
    -- Force all linked profiles through entity sync, even if Casdoor differs.
    EXECUTE format('UPDATE %s SET qr_key=COALESCE(NULLIF(qr_key,''''),gen_random_uuid()::text),
        privacy_settings=COALESCE(privacy_settings,''{}''::jsonb),user_type=COALESCE(user_type,0),
        sync_version=nextval(''public.privchat_user_entity_sync_version_seq'')',target);
    EXECUTE format('ALTER TABLE %s ALTER COLUMN user_id SET NOT NULL,
        ALTER COLUMN user_id SET DEFAULT nextval(''public.casdoor_user_id_seq''),
        ALTER COLUMN user_type SET NOT NULL, ALTER COLUMN user_type SET DEFAULT 0,
        ALTER COLUMN privacy_settings SET NOT NULL,
        ALTER COLUMN sync_version SET NOT NULL,
        ALTER COLUMN sync_version SET DEFAULT nextval(''public.privchat_user_entity_sync_version_seq''),
        ALTER COLUMN qr_key TYPE varchar(64), ALTER COLUMN qr_key SET NOT NULL,
        ALTER COLUMN qr_key SET DEFAULT gen_random_uuid()::text', target);
    EXECUTE format('CREATE UNIQUE INDEX IF NOT EXISTS ux_casdoor_im_user_id ON %s(user_id)',target);
    EXECUTE format('ALTER TABLE %s ADD CONSTRAINT ck_casdoor_im_user_identity
        CHECK(user_id>0 AND user_type BETWEEN 0 AND 3)',target);
    EXECUTE format('CREATE UNIQUE INDEX IF NOT EXISTS ux_casdoor_im_qr_key ON %s(qr_key)',target);
    EXECUTE format('CREATE UNIQUE INDEX IF NOT EXISTS ux_casdoor_im_subject ON %s(id)
        WHERE id IS NOT NULL AND id<>''''',target);
    EXECUTE format('CREATE INDEX IF NOT EXISTS ix_casdoor_im_sync_version ON %s(sync_version)',target);
    EXECUTE format('CREATE INDEX IF NOT EXISTS ix_casdoor_im_name ON %s(lower(name))',target);
    EXECUTE format('CREATE INDEX IF NOT EXISTS ix_casdoor_im_email ON %s(lower(NULLIF(email,'''')))',target);
    EXECUTE format('CREATE INDEX IF NOT EXISTS ix_casdoor_im_phone ON %s(NULLIF(phone,''''))',target);
    EXECUTE format('CREATE INDEX IF NOT EXISTS ix_casdoor_im_type ON %s(user_type)',target);
    EXECUTE format('CREATE INDEX IF NOT EXISTS ix_casdoor_im_created ON %s
        ((COALESCE(public.privchat_casdoor_millis(created_time),0)) DESC)',target);

    -- Preserve all FK actions and deferrability. Parent constraints recreate
    -- partition child constraints; do not add each child a second time.
    FOR fk IN SELECT conrelid::regclass AS relation, conname,
        pg_get_constraintdef(oid) AS definition FROM pg_constraint
        WHERE contype='f' AND confrelid='public.privchat_users'::regclass AND conparentid=0
    LOOP
        EXECUTE format('ALTER TABLE %s DROP CONSTRAINT %I',fk.relation,fk.conname);
        EXECUTE format('ALTER TABLE %s ADD CONSTRAINT %I %s',fk.relation,fk.conname,
            regexp_replace(fk.definition,'REFERENCES (public\.)?privchat_users', 'REFERENCES '||target::text));
    END LOOP;
    -- No CASCADE: unknown dependencies abort the entire transaction.
    DROP TABLE public.privchat_users;
    DROP SEQUENCE public.privchat_users_user_id_seq;
    EXECUTE format('CREATE TRIGGER privchat_casdoor_before BEFORE INSERT OR UPDATE ON %s
        FOR EACH ROW EXECUTE FUNCTION public.privchat_casdoor_user_before()',target);
    EXECUTE format('CREATE TRIGGER privchat_casdoor_after AFTER INSERT OR UPDATE OR DELETE ON %s
        FOR EACH ROW EXECUTE FUNCTION public.privchat_casdoor_user_after()',target);
    -- Invalidate all pre-cutover IM sessions; Casdoor must prove identity again.
    UPDATE public.privchat_devices SET session_state=3,session_version=session_version+1;
    UPDATE public.privchat_refresh_tokens SET revoked_at=public.now_millis() WHERE revoked_at IS NULL;
END $$;
