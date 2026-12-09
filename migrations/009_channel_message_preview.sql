-- The conversation list is a server projection. NULL means a technical event
-- with no displayable body; an empty string is a valid empty text message.
-- Type numbers are ContentMessageType's permanent storage/wire values.
CREATE FUNCTION public.privchat_message_preview(body text, kind smallint, recalled boolean)
RETURNS text LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE AS $$
DECLARE
    payload jsonb;
    display_text text;
BEGIN
    IF recalled AND kind <> 5 THEN
        RETURN '消息已撤回';
    END IF;
    CASE kind
        WHEN 1 THEN RETURN '[语音]';
        WHEN 2 THEN RETURN '[图片]';
        WHEN 3 THEN RETURN '[视频]';
        WHEN 4 THEN RETURN '[文件]';
        WHEN 6 THEN RETURN '[表情]';
        WHEN 7 THEN RETURN '[名片]';
        WHEN 8 THEN RETURN '[位置]';
        WHEN 9 THEN RETURN '[链接]';
        WHEN 10 THEN RETURN '[聊天记录]';
        WHEN 11 THEN RETURN '[红包]';
        WHEN 12 THEN RETURN '[转账]';
        ELSE NULL;
    END CASE;

    BEGIN
        payload := body::jsonb;
    EXCEPTION WHEN invalid_text_representation OR untranslatable_character OR numeric_value_out_of_range THEN
        payload := NULL;
    END;
    IF jsonb_typeof(payload) = 'object' THEN
        -- Internal events are not notification text, even if they carry a body.
        IF kind = 5 AND (payload ? 'event' OR payload ? 'event_type'
            OR COALESCE(payload->>'type', '') LIKE 'system.%') THEN
            RETURN NULL;
        END IF;
        IF jsonb_typeof(payload->'content') = 'string' THEN
            display_text := payload->>'content';
        ELSIF kind IN (0, 5) THEN
            RETURN NULL;
        END IF;
    ELSIF jsonb_typeof(payload) = 'array' THEN
        IF kind IN (0, 5) THEN RETURN NULL; END IF;
    ELSIF jsonb_typeof(payload) = 'string' THEN
        display_text := payload #>> '{}';
    ELSE
        display_text := body;
    END IF;
    IF recalled THEN
        RETURN '消息已撤回';
    END IF;
    IF kind NOT IN (0, 5) AND COALESCE(btrim(display_text), '') = '' THEN
        RETURN '[自定义消息]';
    END IF;
    RETURN btrim(regexp_replace(COALESCE(display_text, ''), '[[:space:]]+', ' ', 'g'));
END;
$$;

-- One indexed top-1 lookup inside a batch query per page. Order matches the
-- canonical message head, including a deterministic tie-breaker for legacy pts.
CREATE INDEX idx_privchat_messages_preview
    ON public.privchat_messages (channel_id, pts DESC, message_id DESC)
    WHERE deleted = false
      AND public.privchat_message_preview(content, message_type, revoked) IS NOT NULL;

-- Cover every writer, including HTTP sends, legacy inserts, recall and deletion.
-- Touching the channel invokes its existing sync-version trigger in the SAME
-- transaction. No message timestamp is ever used as a synchronization version.
CREATE FUNCTION public.privchat_message_preview_changed()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF (OLD.content, OLD.message_type, OLD.revoked, OLD.deleted,
            OLD.created_at, OLD.pts, OLD.channel_id, OLD.message_id)
            IS NOT DISTINCT FROM
           (NEW.content, NEW.message_type, NEW.revoked, NEW.deleted,
            NEW.created_at, NEW.pts, NEW.channel_id, NEW.message_id) THEN
            RETURN NEW;
        END IF;
    END IF;
    IF TG_OP = 'DELETE' THEN
        UPDATE public.privchat_channels SET updated_at = public.now_millis()
        WHERE channel_id = OLD.channel_id;
        RETURN OLD;
    END IF;
    UPDATE public.privchat_channels SET updated_at = public.now_millis()
    WHERE channel_id = NEW.channel_id;
    IF TG_OP = 'UPDATE' AND OLD.channel_id <> NEW.channel_id THEN
        UPDATE public.privchat_channels SET updated_at = public.now_millis()
        WHERE channel_id = OLD.channel_id;
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER privchat_messages_preview_changed
AFTER INSERT OR UPDATE OR DELETE ON public.privchat_messages
FOR EACH ROW EXECUTE FUNCTION public.privchat_message_preview_changed();

-- Existing clients may already have a channel watermark from the empty-preview
-- contract. Invalidate it once so their next incremental sync also gets bodies.
-- The existing BEFORE UPDATE trigger allocates fresh versions from the sequence.
UPDATE public.privchat_channels SET sync_version = sync_version;
