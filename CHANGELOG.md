# Changelog

## v2.2.26 - 2026-12-29

### 新增

- 可选外部命令钩子（JSON argv，不经 shell）：`BOIL_HOOK_AFTER_TIMER` 在全局定时一轮处理完后运行一次；`BOIL_HOOK_AFTER_CHANGE` 在 daemon 于一轮之外确认换 IP 成功后运行（Telegram `/change`、单台定时、预检重试、延迟跟进）。占位符 `{server_id}` / `{chat_id}` / `{ts}`。
- Telegram `/checkip`、`/checkip <server id>` 与开始菜单「🔍 IP 检测」：运行 `BOIL_CHECKIP_COMMAND`，立即回复「🔍 已开始检测，结果稍后发送」；未配置时回复「未配置 IP 检测」。
- 命令后台启动、不等待，失败只记 WARN，不影响换 IP；CLI（含 `boil change`）永远不运行钩子。不配置时行为不变。

## v2.2.25 - 2026-12-08

### 修复

- 识别 Boil API 自 2026-12-07 起返回的英文频率限制 `Rate limited; next available time: …`（以及 HTTP 429），不再把批量定时里第 2、3 台 Boil VPS 直接判为「换 IP 失败」。
- Boil 返回的下次可用时间不在未来（实际是上一次换 IP 的时间）时，不再信任它：先等已学习的 cooldown，仍被拒则按 30 秒 / 1 / 2 / 5 / 10 分钟退避；连续 6 次被拒后停止并报告「频率限制中」，不会紧密循环请求。被拒的请求不消耗次数。
- `changeIP` 成功后，下次可用时间至少为「本次请求时间 + 已学习 cooldown」，批量定时会主动等待，而不是立刻让下一台撞限制。
- 频率限制改为 WARN 日志，生产日志里可以直接看到。

## v2.2.24 - 2026-11-25

### 改进

- FACHost Seednet 确认窗口从 120 秒延长到 5 分钟（每 10 秒查询一次），DDNS / 解析缓存较慢时真实成功不再误报失败。
- 第 1 轮窗口结束时 VPS 可达且仍是旧 IP：改为后台等 25 分钟后先查询，仍未变化才发第 2 次重拨（原来约 20 秒后立即重拨）；窗口内一直不可达：不重拨，25 分钟后再查一次并报告最终结果。每次最多仍为 2 次重拨。
- 后台跟进不占用全局换 IP 锁、不阻塞定时任务的逐台处理；结果作为单独的 Telegram 消息发送（✅ 含迟到的成功 / ❌ 确认未变化 / ⚠️ 仍未知）。

### 安全

- `fachost_seednet` 新增可选 `known_hosts_path` / `host_key_alias`：配置后 SSH 主机密钥固定（`StrictHostKeyChecking=yes`、`HostKeyAlias`、忽略 ssh_config），旧 IP 分给别人时不会连到陌生机器；不配置保持原 accept-new。

## v2.2.23 - 2026-11-25

### 新增

- 新增 `tcscloud_seednet` Provider：通过专用 SSH key 在 Tcscloud 动态 IP VPS 内部调用厂商 `getip` / `changeip` 接口，支持 Telegram 查 IP / 手动换 IP、`/status` 和全局定时换 IP。
- 换 IP 在 VPS 上分离启动（SSH 会因 IP 变化断开），等待 30 秒后每 10 秒查询一次，最长 5 分钟；只以查到不同的有效公网 IPv4 作为成功依据。窗口结束时 VPS 可达且仍是旧 IP 才最多再换一次；不可达只报告未确认。
- 确认窗口内不占用全局换 IP 锁，其他服务器的换 IP 不会被阻塞。

### 安全

- `tcscloud_seednet` 的 SSH 主机密钥固定在专用 known_hosts（`StrictHostKeyChecking=yes`、`HostKeyAlias`、忽略 ssh_config），旧 IP 被分配给别人时不会连到陌生机器执行命令；远程命令为固定常量，配置不能注入命令。

## v2.2.22 - 2026-10-09

### 新增

- Telegram 开始菜单在「➕ 添加服务器」下方新增「🔑 修改 Token」，并新增 `/edittoken` 命令；选择 Boil 服务器后发送新 Token，先用 getIP 验证通过才保存并即时生效，无需重启服务。

## v2.2.21 - 2026-10-08

### 改进

- Telegram `/servers` 根据各 Provider 返回的当前公网 IP 显示对应地区；配置中的 IP 与地区匹配时直接复用，IP 变化或地区缺失时才重新查询 GEO。
- 成功查询的地区按服务器与当前 IP 缓存在运行进程内，避免重复 GEO 请求；查询失败时回退到原有地区，不改写 `config.env`。
- GEO 查询增加国家代码，未单独本地化的国家也可以显示对应国旗。

## v2.2.20 - 2026-10-08

### 新增

- 新增 `pqs` Provider，使用 PQS 查询 API 获取当前公网 IPv4，并通过更换 API 提交动态 IP 切换。
- PQS 每次只提交一次更换请求，随后在约第 5、15、30 秒最多查询三次；只以查询到不同的有效公网 IPv4 作为成功依据。
- PQS 未确认请求进入至少 30 分钟冷却；下一次触发先确认上次结果，仍未变化才允许第二次提交，第二次仍未确认后停止自动重试。

### 安全

- PQS Token 仅保存在 Provider 配置中，Debug、错误信息和运行日志不会输出 Token 或完整 API URL。
- PQS 外部 HTTP 行为支持本地 Mock 验证；测试不会请求真实查询或更换接口。

## v2.2.19 - 2026-09-30

### 修复

- FACHost `/re-pppoe` 返回 HTTP 成功、`status=success`、`changed=true` 和有效新公网 IPv4 后，立即记录厂商确认结果并禁止再次拨号。
- FACHost 每轮网络恢复确认窗口从 60 秒延长到 120 秒，按 5 秒间隔和 deadline 轮询；仅在结果未知或明确失败且整轮未发现 IP 变化时才允许第二轮。
- FACHost reconnect 继续硬性限制最多两轮；厂商已确认但网络尚未恢复时返回待确认状态，不再误报换 IP 失败。
- Telegram、Timer 和 CLI 将本次 reconnect 轮数显示为“本次拨号尝试”，并将接口 `dial_count` 单独显示为“接口拨号计数”，不再解释为每日 5 次额度。
- 增加 FACHost 每轮拨号、结构化响应、确认轮询、deadline 和最终尝试次数的安全日志，不记录 SSH 凭据或原始响应正文。

## v2.2.18 - 2026-09-27

### 新增

- 新增 `fachost_seednet` Provider，通过专用 SSH key 在目标 VPS 内查询真实公网 IPv4，并从内网调用 PPPoE 重拨接口。
- FACHost reconnect 每轮只发送一次拨号请求，随后重新建立 SSH 连接确认公网 IP；每轮最多 60 秒、最多两轮，绝不自动发起第三轮。
- Telegram `/servers`、`/status`、手动换 IP、CLI 和 Timer 统一支持 Boil 与 FACHost Server。
- FACHost 拨号响应中的 `dial_count` 可用于展示当日已用次数和按每日 5 次上限计算的剩余次数。

### 兼容性与安全

- 旧 `BOIL_SERVERS` 未配置 `provider` 时继续默认使用 `boil`，无需迁移。
- FACHost 两轮确认失败后停止，不进入通用 Timer Retry；SSH 断连、超时或响应丢失只进入 IP 确认阶段，不会立即重发拨号请求。
- FACHost 配置不保存 Boil Token 或 SSH 明文密码，私钥仅保存在主控机的受限路径中。

## v2.2.17 - 2026-08-22

### 修复

- 移除 v2.2.16 引入的换 IP 成功后自动 IPv4 解锁检测。
- `install.sh` 和 `update.sh` 不再安装或更新 IPQuality 脚本及其依赖。
- Timer、Retry 和手动 `/change` 成功流程恢复为 v2.2.15 行为，同时保留 cooldown 学习与等待逻辑。

## v2.2.16 - 2026-08-21

### 新增

- 换 IP 成功并确认新 IP 后，自动执行 IPv4 解锁检测。
- 解锁检测支持 TikTok、Disney+、Netflix、YouTube、Amazon Prime Video、Reddit 和 ChatGPT。
- 解锁检测使用 IPQuality 的 JSON 输出解析结果，只展示精简的流媒体/AI 解锁状态。
- IPQuality 检测失败、超时或单项失败不会影响换 IP 成功状态。
- `install.sh` 和 `update.sh` 会自动准备本地 IPQuality 脚本和所需依赖。

## v2.2.15 - 2026-08-05

### 修复

- `changeIP` 成功后直接使用 `next_allowed_at` 建立全局 cooldown，不再等下一台 VPS 撞频率限制后才学习。
- 修复 `ChangeAcceptedButUnconfirmed` 场景下已经成功提交换 IP 请求但未建立 cooldown 的问题。
- 兼容 Boil API 返回繁体「頻率限制」的 rate-limit fallback 文案。
- 防止批量 Timer 在上一台成功提交后继续让后续 VPS 立即撞相同的 `changeIP` 频率限制。

## v2.2.14 - 2026-08-04

### 修复

- 修复 Boil API 返回繁体「下次可用時間」时无法识别 rate-limit cooldown 的问题。
- 修复 Timer 将繁体 rate-limit 响应误当普通 HTTP 400，导致批量任务直接进入下一台 VPS 并继续撞相同 cooldown 的问题。

## v2.2.13 - 2026-08-03

### 修复

- `/change` 确认页改为实时调用 `getIP` 查询当前 IP，不再使用配置中的旧地址作为当前 IP。
- Timer / Retry 增加全局 `changeIP` cooldown 学习与节流，遇到频率限制时会记录下次可用时间并持久化。
- cooldown 会根据 Boil 返回的下次可用时间动态向上修正，并加入安全余量，避免后台任务反复撞频率限制。
- 手动 `/change` 命中 cooldown 时保持 FailFast：提示剩余等待时间后结束本次操作。
- 后台 Timer / Retry 命中 cooldown 时会先通知 Telegram，然后等待 cooldown 结束并继续当前 VPS。

## v2.2.12 - 2026-07-29

### 修复

- 后台定时换 IP 在换 IP 前查询当前 IP 失败时，不再直接结束；会按 5 分钟、30 分钟、1 小时进行三次后台重试。
- 重试只针对失败的单台 VPS，成功获取当前 IP 后继续该 VPS 的换 IP 流程，不会重新执行整组定时任务。
- Timer 与后台重试共用串行执行锁，避免后台任务并发触发 `changeIP`。
- 手动 `/change` 的 Drop-on-Busy 行为保持不变。

## v2.2.3 - 2026-07-26

### 改进

- 简化首次安装流程，安装阶段只配置 Telegram Bot Token，服务器通过 Telegram 向导添加。
- 添加服务器时自动生成内部 server id，用户不再需要手工填写本地标识。
- 新增服务器时先验证 Token，再填写名称和可选地址，降低首次配置成本。

## v2.1.2 - 2026-07-23

### 修复

- `install.sh` 和 `update.sh` 默认优先下载 GitHub Release 预编译二进制，普通用户不再需要 Rust、Cargo、Git 或源码目录。
- `update.sh` 不再依赖当前目录、本地源码、`/opt/boilchangeip/source` 或 `cargo` 是否在 `PATH` 中。
- 源码编译兜底时按顺序查找 `cargo`、`/root/.cargo/bin/cargo`、`/home/$SUDO_USER/.cargo/bin/cargo`。
- Release 没有对应架构资产时才回退源码编译，并在缺少 Rust/Cargo 时输出明确错误。
- 更新流程继续保留 `/etc/boil/config.env`，更新失败时恢复旧二进制和配置备份，并尝试恢复服务。

### 发布

- GitHub Actions 发布流程现在生成并上传 `boil-linux-amd64` 和 `boil-linux-arm64`。
- 安装和更新脚本会自动识别 `amd64` 与 `arm64` 并下载对应资产。

## v2.1.1 - 2026-07-23

### 修复

- 修复 `update.sh` 依赖本地长期源码目录，导致普通安装用户无法更新的问题。
- `install.sh`、`update.sh` 和 `uninstall.sh` 现在均可从任意工作目录独立执行。
- 安装、更新和卸载流程不再依赖调用者当前目录。
- `update.sh` 改为使用临时目录下载源码和构建，不再要求本地源码目录存在。
- 统一脚本中的 GitHub 仓库、二进制路径、配置路径和 systemd 服务名称。
- 更新时继续保留 `/etc/boil/config.env`。
- 更新失败时恢复旧二进制和配置备份，并尝试重新启动服务。

### 项目状态

- boilchangeip 已从 Fork 脱离，作为独立项目维护。

## v2.1.0 - 2026-07-23

### 新增

- Telegram Bot 新增一次性配对码流程，`boil setup` 生成 `/pair CODE`，成功后自动保存 `TG_CHAT_ID` 并同步 Menu。
- Telegram `/start` 改为 Inline Keyboard 主菜单，支持直接进入添加服务器、服务器列表、状态、换 IP、Timer 和帮助。
- Telegram 新增交互式添加服务器向导，支持名称、地址、Token 分步录入，并自动识别国家/地区和国旗。
- Telegram `/servers` 支持服务器管理按钮：状态、换 IP、定时任务、编辑、删除、上移和下移。
- Telegram 新增服务器编辑流程，支持修改名称、地址、Token 和重新验证。
- Telegram 新增服务器删除确认流程，删除服务器时同步删除该服务器自己的定时任务。
- Telegram `/status` 新增本地生成的图片卡片，显示服务器名称、地区、地址、状态和下次换 IP 倒计时。

### 改进

- 服务器展示统一为用户填写名称、国家/地区和地址，不显示内部 server id 或 Token。
- 图片卡片生成失败或 Telegram `sendPhoto` 失败时自动回退为安全文本。
- Bot 代码拆分为命令、callback、配对、添加向导、编辑、删除、列表、格式化、状态和 Timer UI 等模块。
- 状态卡倒计时不再引入额外 `chrono` 直接依赖，复用项目现有 HH:MM 解析逻辑。

### 兼容性

- v2.0.2 的 `BOIL_SERVERS` 配置可直接读取；新增的 `address`、`country`、`flag` 和 `resolved_ip` 字段均为可选。
- 已存在 `TG_CHAT_ID` 的配置继续有效，不需要重新配对。
- 重新保存配置时继续保留 Token、服务器名称、启用状态、全局定时和每台服务器定时。

### 安全

- 未完成配对前，除 `/start` 和 `/pair` 外的管理命令均拒绝访问。
- 已绑定后，其他 chat 的普通消息和 callback 都会被拒绝。
- Token、配对码和服务器地址不会进入 Telegram callback；Token 不会展示在状态卡或服务器列表中。

## v2.0.2 - 2026-07-23

### 改进

- `install.sh` 和 `update.sh` 支持 `BOIL_VERSION`、`BOIL_TAG` 指定版本，继续支持 `BOIL_BRANCH=develop`。
- `update.sh` 更新前会备份 `/etc/boil` 到带时间戳的安全目录，更新失败时恢复配置备份并尝试恢复服务。
- `update.sh` 指定不存在版本或分支时会明确报错，不覆盖当前安装。
- `uninstall.sh` 默认改为普通卸载，只删除 systemd 服务和二进制，保留 `/etc/boil`。
- `uninstall.sh --purge` 才会要求输入 `DELETE` 并彻底删除 `/etc/boil` 和安装器维护的 `/opt/boilchangeip`。
- README 补充普通卸载、彻底卸载、版本选择和更新备份说明。

### 安全

- 更新备份只输出备份目录路径，不打印配置文件内容，避免泄露 Token 或 Telegram Bot Token。
- 更新失败恢复配置时不会输出配置内容。
- 卸载脚本继续保留 Rust、Cargo、Git 和用户自己 clone 的仓库。

## v2.0.1 - 2026-07-23

### 新增

- Telegram Bot 增加原生命令菜单，支持在私聊输入框 Menu 中选择 `/start`、`/help`、`/status`、`/check`、`/change` 和 `/timer`。
- Telegram `/timer` 增加可视化管理面板，支持新建、编辑、关闭和刷新定时换 IP。
- Timer 支持独立的全局任务 `BOIL_GLOBAL_TIMER`，可与每台 Server 自己的 `timer` 同时存在。
- 安装脚本支持首次安装、自动安装依赖、编译 Release、创建并启动 systemd 服务。
- 更新脚本支持一条命令升级、main/develop 分支、detached HEAD 处理、保留 `/etc/boil` 配置、停止服务后替换二进制并重启验证。
- 卸载脚本改为默认彻底卸载，输入 `DELETE` 后删除 systemd 服务、二进制、`/etc/boil` 和安装器维护的源码目录。

### 改进

- 全局 timer 触发时按当前 `enabled=true` Server 集合顺序执行，单机 timer 只处理对应 Server。
- `change_ip` 执行点增加进程内全局互斥，避免 CLI、Telegram 和 Timer 同时发出并发换 IP 请求。
- 配置持久化改为一次生成完整文件并 rename，保留 `config.env` 中其他字段和注释。
- README 和 `config.env.example` 更新为新版 Token API、多 VPS、Telegram timer 和安装脚本说明。

### 兼容性

- 旧的 `BOIL_SERVERS[].timer` 配置继续有效，不需要手动迁移。
- 未配置 `BOIL_GLOBAL_TIMER` 时，全局定时任务为 `None`。
- `BOIL_GLOBAL_TIMER` 为空、非法 JSON 或 cron 字段明显非法时会返回明确配置错误。

### 安全

- Token 不进入 Telegram callback、Debug、错误文案或结果结构。
- `update.sh` 拒绝覆盖安装器源码目录中的未提交修改。
- `uninstall.sh` 限定删除安装器维护路径，保留 Rust、Cargo、Git 和用户自己 clone 的仓库。

## v2.0.0 - 2026-07-23

### 新增

- 迁移到新版 Boil Token API。
- 支持多 VPS 配置、明确选择 Server 和顺序批量换 IP。
- 新增可 mock 的 HTTP Client 和新版 reconnect 服务层。

### 移除

- 移除旧账号密码、router_id/interface、`/login`、`/api/query_all` 和 `/api/reconnect` 主路径。
