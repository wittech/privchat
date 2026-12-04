CREATE TABLE public.privchat_casdoor_sessions (
    session_key varchar(64) PRIMARY KEY,
    user_id bigint NOT NULL,
    device_id uuid NOT NULL,
    session_version bigint NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX privchat_casdoor_sessions_device ON public.privchat_casdoor_sessions(user_id, device_id);
