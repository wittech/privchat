请帮我分析当前源码和数据库结构设计，请完成以下任务:
casdoor的代码路径：/Users/jiangyong/Documents/GitHub/casdoor；

# 1、将privchat_users的字段融合到casdoor的user表里面去，不单独维护用户体系；
原始的表privchat_users如下：
CREATE TABLE public.privchat_users (
    user_id bigint NOT NULL,
    username character varying(64),
    phone character varying(20),
    email character varying(255),
    password_hash character varying(255),
    display_name character varying(128),
    avatar_url text,
    user_type smallint DEFAULT 0,
    status smallint DEFAULT 0,
    privacy_settings jsonb DEFAULT '{}'::jsonb,
    created_at bigint DEFAULT public.now_millis() NOT NULL,
    updated_at bigint DEFAULT public.now_millis() NOT NULL,
    last_active_at bigint,
    sync_version bigint DEFAULT nextval('public.privchat_user_entity_sync_version_seq'::regclass) NOT NULL,
    business_system_id character varying(64),
    qr_key character varying(16) NOT NULL
);

以上字段按以下规则进行处理：
- user_id，int64，默认值为自动增长id；唯一索引；bigint unique；需要额外增加字段到user.go代码里面的type User struct里面增加字段定义；
- username varchar(64)，用user表的name替代；不新增字段；privchat代码里面涉及这个引用的需要修改代码；
- phone varchar(20)，用user表的phone替代；不新增字段；字段一致；
- email varchar(255)，用user表的email替代；不新增字段；字段一致；
- password_hash varchar(255)，使用user表的password代替；不新增字段；但是密码算法是字段password_type和password_salt决定的，默认采用pbkdf2-sm3算法；privchat里面不涉及认证的问题，不需要验证密码吧，这里的相关的逻辑代码是不是可以不用处理。
- display_name varchar(128)，使用user表的display_name代替；不新增字段；字段一致；
- avatar_url text，使用user表的avatar代替；不新增字段；privchat代码里面涉及这个引用的需要修改代码；
- user_type smallint，0表示普通用户；1表示系统用户，例如系统通知账号；2表示	机器人 Bot；3表示私人助理；需要额外增加字段到user.go代码里面的type User struct里面增加字段定义；
- status smallint；不需要增加字段，user表里面有is_forbidden替代status为2；is_deleted替代status为3；默认所有的用户只要没有这两个属性的都是status为0的Active：正常、活跃状态；status为1未激活的非活跃状态无意义，请根据以上逻辑调整相关代码；
- privacy_settings jsonb，需要额外增加字段到user.go代码里面的type User struct里面增加字段定义；
- created_at bigint，使用user表的created_time string代替；不新增字段；字段类型不同，请调整对应逻辑代码；
- updated_at bigint，使用user表的updated_time string代替；不新增字段；字段类型不同，请调整对应逻辑代码；
- last_active_at bigint，使用user表的last_signin_time string代替；不新增字段；字段类型不同，请调整对应逻辑代码；
- sync_version bigint；默认值nextval('public.privchat_user_entity_sync_version_seq'::regclass)，需要额外增加字段到user.go代码里面的type User struct里面增加字段定义；
- business_system_id varchar(64)，需要额外增加字段到user.go代码里面的type User struct里面增加字段定义；
- qr_key varchar(64) notnull，需要额外增加字段到user.go代码里面的type User struct里面增加字段定义；默认值用uuid填充；

# 2、改造privchat认证逻辑和token体系
- 尽量不改动原有逻辑，通过配置增加oidc的认证和token签发逻辑，对接casdoor的认证中心，使用https://github.com/casdoor/casdoor-rust-sdk

其余的表结构保持不变，只将user表对应的结构和逻辑替换，请完成代码优化及整体检查代码逻辑和缓存是否能确保正常运行和抗住百万级并发。