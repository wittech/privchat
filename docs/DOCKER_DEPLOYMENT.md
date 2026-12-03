# Docker 部署（Casdoor / PrivChat 拆库）

镜像构建只编译程序，不连接数据库、不初始化表，也不需要 `database_url` BuildKit secret。
SQLx 的 `query!` 宏原先会在编译时连接 `DATABASE_URL` 检查列类型，并不是 Dockerfile 执行了迁移。
现在使用随源码提交的 `.sqlx/query-*.json` 和 `SQLX_OFFLINE=true` 完成编译期检查。
数据库迁移是部署时独立执行的操作。

## 构建目录与版本

需要 Docker Engine / Docker Desktop（Linux containers）和 Docker Compose v2。
三个目录必须相邻，目录名与下面一致：

```text
python/
  privchat/             # Dockerfile、Dockerfile.dockerignore、Cargo.lock、.sqlx/
  msgtrans/             # 2c3086dc3b12da75aa20f0fbec448620b9a126e9
  privchat-protocol/    # c5cbe557090deeb8b9f41d53ff0414ce949bb8ef
```

在 `privchat` 目录中执行：

```sh
docker compose build privchat
```

也可以在三个目录的父目录执行：

```sh
docker build -f privchat/Dockerfile -t privchat:local .
```

构建使用 Rust 1.100.1 和协议要求的 flatc 25.12.19；flatc 在 Linux 构建阶段从固定发行标签编译。
Casdoor Rust SDK 由 Cargo 按 `Cargo.toml` 中固定的提交下载，无须本地额外目录。
构建仍需要访问 Debian、GitHub 和 crates.io 下载依赖，但不需要访问翰高或 Redis。
`Dockerfile.dockerignore` 按父目录上下文筛选，只包含三个源码项目，并排除 `.env`、实际配置、密钥、构建缓存和数据目录。
`Cargo.lock` 和 `.sqlx` 必须一起提交，不能只上传 Dockerfile。

## 运行前配置

Compose 使用外部翰高、Redis 和 Casdoor 服务，不自动启动或创建这些服务。
准备现有的 `.env`、`config.toml` 和 `certs/`，它们在运行时注入或只读挂载，不会打入镜像。

`.env` 至少需要：

```dotenv
DATABASE_URL=postgres://USER:URL_ENCODED_PASSWORD@DB_HOST:PORT/privchat
CASDOOR_DATABASE_URL=postgres://USER:URL_ENCODED_PASSWORD@DB_HOST:PORT/casdoor
REDIS_URL=redis://REDIS_HOST:6379
PRIVCHAT_JWT_SECRET=REPLACE_WITH_A_STRONG_RANDOM_SECRET
SERVICE_MASTER_KEY=REPLACE_WITH_A_DIFFERENT_STRONG_RANDOM_SECRET
```

以上是占位示例，不能直接用于启动。保留现有部署中其他必需的密钥配置。
数据库密码中的 `$`、`&`、`@` 等字符使用 URL 编码。容器内的 `127.0.0.1` 指向容器本身；
数据库和 Redis 地址须能从容器访问。Docker Desktop 上的宿主机服务可使用 `host.docker.internal`。
Linux 宿主机使用容器可达的实际地址。

`config.toml` 中保持拆库配置：

```toml
[account]
mode = "PLATFORM"
user_table = "public.user"

[account.directory]
database_url_env = "CASDOOR_DATABASE_URL"
organization = "organization_hn"

[gateway.tls]
cert = "./certs/server.crt"
key = "./certs/server.key"
```

这是配置片段，不能替代完整配置文件。容器工作目录为 `/var/lib/privchat`；
现有本地存储路径 `./storage/files` 落在持久化卷内。其他绝对路径须改成容器路径并配置对应挂载。
文件服务的 `server_api_base_url` 和存储源的 `base_url` 要填写客户端可访问的实际域名/地址。
如果使用 OIDC 或 RS256，另行只读挂载其证书/密钥目录，并修改配置为容器可读的路径。

网关证书必须预先准备，复用已有正式证书；首次生成可在有 Bash/OpenSSL 的环境执行
`bash scripts/gen-server-tls.sh <客户端使用的域名或IP> certs`。
Linux 上容器以 UID/GID `10001:10001` 运行，私钥应由该用户拥有、权限为 `600`，证书可为 `644`。
不要每次启动重新生成网关身份。Compose 对配置和证书采用必须已存在的只读挂载。

## 表结构初始化与升级

当前已初始化的翰高实例无需重新建表。以后升级业务结构时，在切换服务版本前显式执行：

```sh
docker compose run --rm migrate
```

该命令只使用 `DATABASE_URL` 对 **privchat** 库执行嵌入程序的迁移，使用现有迁移账本和校验和，
不是删除重建。它不会替 Casdoor 创建原生表，也不会自动调用拆库切换过程。

全新实例按下面顺序操作一次：

1. 通过 Casdoor 自身的初始化流程在 **casdoor** 库创建完整原生表。
2. 执行上面的 `migrate`，在 **privchat** 库应用迁移。
3. 在空的 **privchat** 库通过数据库客户端执行 `CALL public.privchat_enable_split_directory();`。
   有历史用户时先完成身份迁移方案，不能直接调用此过程。
4. 在 **casdoor** 库执行 `integrations/casdoor/001_directory_outbox.sql`，再执行
   `CALL privchat_integration.install_directory('public."user"'::regclass);`。
5. 在 Casdoor 中准备组织、用户和认证应用，确认 `owner` 与 `organization` 配置一致。

已有实例不要重复执行第 3 步。完整身份迁移说明见 [Casdoor 集成文档](CASDOOR_INTEGRATION.md)。

## 启动和检查

完成运行配置及数据库准备后，在 `privchat` 目录执行：

```sh
docker compose up -d privchat
docker compose logs -f privchat
docker compose ps
```

发布端口为 TCP/QUIC `9001`、WebSocket `9080` 和文件 HTTP `9083`。
正式部署文件 HTTP 服务时，按现有 [反向代理部署说明](../deploy/README.md) 配置 TLS 和端口暴露范围。
管理接口没有在 Compose 中发布到宿主机。
停止容器不会删除存储卷；不要使用 `docker compose down -v` 清理真实部署的数据。

## 修改 SQL 后刷新离线数据

只有开发阶段变更了 SQLx 宏查询或相关表结构，才需要连接已迁移的开发数据库重新生成缓存。
Docker 构建过程中不执行这些命令：

```sh
cargo install sqlx-cli --version 0.8.6 --locked --no-default-features --features rustls,postgres
# DATABASE_URL 指向已经迁移好的开发用 privchat 库，不能是 casdoor 库。
# 生成时取消 SQLX_OFFLINE；完成后检查并提交 .sqlx/ 与 Cargo.lock。
cargo sqlx prepare -- --bin privchat
```

验证离线编译（PowerShell）：

```powershell
$env:SQLX_OFFLINE = "true"
cargo check --locked --bin privchat
```

`.sqlx` 只保存查询文本、参数和返回列类型，不含数据库密码或业务行数据。
离线模式不能检测数据库自行变更的结构；迁移或查询变更后必须刷新缓存并跑数据库测试。
机制说明见 [SQLx 0.8.6 FAQ](https://github.com/launchbadge/sqlx/blob/v0.8.6/FAQ.md)。
