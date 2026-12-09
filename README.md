# Sunshine Hub

Sunshine Hub 是一个自托管的 Sunshine 管理面板。它能发现局域网里的 Sunshine 主机、审批 Moonlight 配对、管理 Sunshine 应用和串流设置，也能在浏览器里打开远端桌面或游戏。

## 快速开始

在能访问 Sunshine 的 Linux 主机或 NAS 上运行。镜像内置网页串流网关。 [GHCR 镜像](https://github.com/Zero-kit/sunshine-hub/pkgs/container/sunshine-hub)

```sh
docker run -d --name sunshine-hub --restart unless-stopped \
  --network host -v moonlight-hub:/data ghcr.io/zero-kit/sunshine-hub:latest
```

1. 在浏览器打开 `http://部署机IP:8080`，按向导创建 Hub 账号，保存发现设置。
2. 等待主机出现，或点「新增主机」输入地址。在主机卡片点「初始化 Sunshine」或「连接 Sunshine」，按提示保存 Sunshine 管理账号。
3. 在浏览器串流时，点「启用网页串流 → 开始配对」。配对后可从「网页串流」打开桌面，或从「启动应用」选择游戏。
4. 使用原生 Moonlight 时，在客户端添加卡片上的连接地址并发起配对。回 Hub 点「Moonlight PIN」，选中待配对设备，输入客户端显示的四位 PIN。

命名卷 `moonlight-hub` 保存 Hub 账号、主机和配对记录。升级或重建容器时继续挂载同一个卷。首次启动可用 `-e HUB_SETUP_PORT=其他端口` 调整监听端口。

## 项目功能

| 功能 | 用法 |
| --- | --- |
| 自动发现主机 | Hub 在 Sunshine 所在局域网监听 mDNS，并扫描指定的 IPv4 网段。IP 变化后，Hub 按 Sunshine 的主机 ID 更新原记录并保留别名。 |
| 手动添加主机 | 输入 IPv4、IPv6 或 DNS 主机名，可选填自定义端口和显示名称。 |
| 查看状态和连接地址 | 主机卡片显示空闲、会话占用或离线，并提供可直接填入 Moonlight 的连接地址。 |
| 网页串流 | 在浏览器控制桌面和游戏，可选择画质和传输方式。播放器的「控制 → 网络」可开启悬浮窗，游玩时可查看延迟和 WebSocket 实际码率、帧率。 |
| Hub 登录 | 首次设置时创建账号。登录后可在网页修改用户名和密码。 |
| 在网页完成 PIN 审批 | 先在 Moonlight 发起配对，再回 Hub 选择待配对设备、输入四位 PIN。弹窗会自动刷新请求，并显示 Sunshine 返回的结果。 |
| 管理 Sunshine | 连接管理账号后，从主机卡片打开「管理 Sunshine」，编辑应用列表、码率上限和 HEVC / AV1 设置。 |
| 配置和诊断配对接口 | 在网页输入 Sunshine 管理账号和密码即可启用配对。卡片分别显示主机状态和最近一次配对接口检测结果。 |

## 界面预览

截图中的主机、地址和配对请求均为演示数据。

### 主机列表

在主机卡片查看在线状态、复制 Moonlight 连接地址、管理 Sunshine 或打开配对。启用网页串流网关后，卡片也会显示串流和分辨率入口。

![Sunshine Hub 主机列表，显示在线状态、Moonlight 连接地址、网页串流和管理入口](docs/images/host-list.jpg)

### PIN 配对

在 Hub 选中待配对的设备，输入 Moonlight 显示的四位 PIN。

![Sunshine Hub 的 PIN 配对弹窗，显示待配对设备、设备名称和 PIN 输入框](docs/images/pin-pairing.jpg)

## 工作方式

- **Sunshine** 运行在提供桌面或游戏的电脑上。**Hub** 运行在能访问该电脑的局域网主机上，负责发现地址和向 Sunshine 提交 PIN。
- **浏览器** 访问 Hub 网页。mDNS 发现发生在 Hub 所在的局域网，浏览器通过网页读取结果。
- **Moonlight** 用卡片上的地址直连 Sunshine，发起配对、显示 PIN 并运行串流。
- **Moonlight Web Stream** 是网页串流的客户端。它与 Sunshine 配对，处理音视频和远程输入，并把会话提供给 Hub 内的浏览器播放器。

异地使用原生 Moonlight 时，客户端需要能访问 Sunshine。用网页串流时，浏览器访问 Hub，部署机连接 Sunshine。网络路径和 HTTP 或 HTTPS 由部署环境选择。

## Docker 部署与更新

### 使用 Compose 部署

在项目目录准备配置与数据目录。Compose 使用宿主机网络接收 mDNS，Hub 从宿主机网卡识别扫描网段。

```sh
umask 077
mkdir -p data
cp -n hub.example.json data/hub.json
cp -n .env.example .env
id -u
id -g
```

1. 示例配置默认监听 `127.0.0.1:8080`。要从其他设备打开网页，将 `data/hub.json` 中的 `bind` 改为这些设备可达的宿主机 IP 地址。首次打开时按向导创建账号。
2. 在 `.env` 中把 `HUB_UID` 和 `HUB_GID` 填成拥有 `data/` 目录的非 root 用户的 UID 和 GID。确保该用户可读配置、可写目录。HTTPS 的证书和私钥可放在 `data/`，配置中的相对路径以此目录为基准。
3. 在 `.env` 中设置 `HUB_IMAGE=ghcr.io/zero-kit/sunshine-hub:latest`，拉取并启动镜像。升级时可再次运行同样的命令。

```sh
docker compose pull
docker compose up -d --no-build --wait
```

配置文件、主机记录和网页保存的配对设置都留在 `data/`。容器重建后会继续使用这些文件。

### 从源码构建镜像

在项目目录构建后，可以将快速开始命令里的镜像替换为 `sunshine-hub:local`。

```sh
docker build -t sunshine-hub:local .
```

使用 Compose 本地构建时，将 `.env` 的 `HUB_IMAGE` 设为 `sunshine-hub:local`，运行 `docker compose up -d --build --wait`。Dockerfile 会从 `vendor/` 编译固定版本的 Moonlight Web Stream 和 Moonlight Common Rust，并生成播放器资源。 [网关源码、许可证与升级步骤](vendor/README.md)

### 镜像发布

推送到 `main` 后，GitHub Actions 运行单测和容器兼容性检查，通过后发布 `linux/amd64` 与 `linux/arm64` 镜像。面向 `main` 的 Pull Request 运行同样的检查。

`latest` 和 `main` 指向同一次构建，`sha-<提交 SHA>` 可锁定具体构建。推送 `v1.0.0` 这类版本标签会发布同名镜像标签。镜像记录了对应的源码提交与网关上游版本。 [Docker 工作流](.github/workflows/docker.yml)

## 下载 Linux 原生包

推送版本标签后，工作流会将对应的 Linux `amd64` 和 `arm64` 原生包上传到 Releases 的 Assets。压缩包包含 Hub、串流网关、播放器资源、示例配置和网关许可证，适用于 Debian 12 或兼容的 Linux 系统。 [Releases](https://github.com/Zero-kit/sunshine-hub/releases)

以 `v1.0.0` 的 `amd64` 包为例，解压后在包目录运行以下命令，再打开 `http://127.0.0.1:8080/` 完成首次设置。

```sh
tar -xzf sunshine-hub-v1.0.0-linux-amd64.tar.gz
cd sunshine-hub-v1.0.0-linux-amd64
cp -n hub.example.json hub.json
HUB_WEB_STREAM_BIN="$PWD/web-stream/web-server" ./moonlight-hub --config hub.json
```

## 从源码启动

需要 Rust 1.85 或更新版本。

```sh
cp hub.example.json hub.json
cargo run --locked --release -- --config hub.json
```

示例配置自动识别本机局域网，并监听 `127.0.0.1:8080`。首次从本机打开面板时，在向导创建 Hub 账号。已有本机模式的部署可以在配置中添加 `"managed_access": true` 来启用登录。

登录后可以从页头打开「Hub 账号」，修改用户名或密码。只改用户名时，新密码留空即可。账号修改后需要重新登录，密码以哈希形式保存到 `hub-access.json`。已有部署可以用原账号登录，修改后由网页设置接管。

浏览器登录有效期为 8 小时，退出登录会立即撤销该浏览器的会话。脚本可以继续使用 HTTP Basic Auth 和原有的 `X-Hub-Request: 1` 请求头。

要从其他设备访问，将 `bind` 改为这些设备可达的 Hub IP 地址。局域网可直接用 HTTP。使用 Hub 自带的 HTTPS 时，把下列 `tls` 字段合并到配置中。

```json
{
  "tls": {"cert": "hub-fullchain.pem", "key": "hub-key.pem"}
}
```

使用同机 HTTPS 反向代理时，让 Hub 监听 `127.0.0.1` 或 `::1`，启用 `trust_loopback_proxy`，并让代理保留原始 Host 和 Authorization，覆盖 `X-Forwarded-Proto` 为 `https`。

原生 Moonlight 客户端需要能够访问 Sunshine 的 GameStream 端口。Sunshine 管理端口只需让 Hub 访问。路由端配置了 IPv4 地址转换时，可通过 `mappings` 让卡片显示转换后的连接地址，并把原网段加入 `networks`。

```json
{
  "networks": ["192.168.1.0/24"],
  "mappings": {"192.168.1.0/24": "10.1.1.0/24"}
}
```

### IPv6

- Sunshine 在配置中设置 `address_family = both` 后可以同时使用 IPv4 和 IPv6。Hub 可将 `bind` 设为自己的 IPv6 地址，例如 `"fd00::20"`。浏览器打开 `http://[fd00::20]:8080/`。也可用 `"::"` 监听所有 IPv6 接口，此时是否同时接收 IPv4 由宿主机决定。镜像首次启动可通过 `HUB_SETUP_BIND` 设定该地址。 [Sunshine 网络设置](https://docs.lizardbyte.dev/projects/sunshine/v2026.214.30634/md_docs_2configuration.html#address_family)
- 在 Hub 的「新增主机」填写 Sunshine 的 IPv6 地址或 DNS 名称。本地 ULA 地址可直接添加。使用全局 IPv6 地址时，将主机所在网段加入 Hub 的 `ipv6_networks`，例如 `"ipv6_networks": ["2001:db8:1234::/64"]`。启用 mDNS 后，Hub 也会用该列表中的网段匹配发现的 IPv6 地址。定时网段扫描使用 IPv4。
- 原生 Moonlight 可手动添加 IPv6 主机。浏览器通过 IPv6 访问 Hub 时，可以在启动串流前打开画质设置的「更多选项」，将传输方式设为 WebSocket。内置网关的 WebRTC 媒体监听使用 IPv4。 [Moonlight 配置指南](https://github.com/moonlight-stream/moonlight-docs/wiki/Setup-Guide)

## 发现与新增

- Hub 启动时扫描配置的网段，每 60 秒重新扫描 GameStream HTTP 默认端口 `47989`。支持在页面手动触发。IPv4 网段总地址数上限为 4096。
- mDNS 在 Hub 所在的局域网监听 `_nvstream._tcp.local.`。多网卡机器可用 `mdns_interfaces` 指定 Hub 的内网网卡地址，例如 `["192.168.1.10"]`。
- 在页面点「新增主机」可填 IP 地址或 DNS 名称、自定义 GameStream HTTP 端口和显示名称。使用相同 Sunshine 主机重新添加，可更新保存的地址和别名。
- 在「管理 Sunshine → 编辑名称」可以修改主机显示名称。留空使用 Sunshine 主机名。离线或未连接管理账号时，从「主机详情」编辑。
- 在「管理 Sunshine」右下角点「删除主机」，可以清除 Hub 保存的地址、别名、网页保存的 Sunshine 管理凭据和当前浏览器记住的分辨率，并在 Hub 中关闭该主机的自动鼠标。离线或未连接管理账号时，从「主机详情」删除。扫描和 mDNS 可以重新发现这台主机。
- Hub 用 Sunshine 的 `uniqueid` 合并记录，换 IP 后保留别名。最近 90 秒内无法确认的主机显示为离线。状态文件默认是配置目录里的 `hosts.json`，也可指定 `state_file`。
- 首页「发现状态 → 发现设置」可以启停 mDNS、定时扫描和「自动识别局域网」，保存后立即生效。「扫描网卡」可指定一张网卡或使用所有可用网卡。选中的网卡离线时，扫描继续使用手动补充的网段。大于 `/20` 的直连网段默认使用包含网卡地址的 `/24`。通过路由访问的其他网段可填入 `networks`，有地址映射时也要包含映射的原网段。手动添加的私有 IPv4 主机可独立于扫描范围访问。

## Sunshine 管理账号与 PIN 配对

Hub 使用 Sunshine 支持待配对列表和 `pairing_id` 的 PIN API，对照版本为 `v2026.914.233613`。

### 在网页配置

1. 在可信局域网中打开 Hub，从主机卡片点「初始化 Sunshine」或「连接 Sunshine」。已有管理账号时，可从「管理 Sunshine」进入「Sunshine 管理账号」。
2. 如果 Sunshine 正在等待首次设置，Hub 会显示「初始化 Sunshine」。填写要创建的账号、密码和确认密码，点「创建账号并启用配对」。如果已有账号，输入现有管理凭据后点「验证并保存」，也可以先测试连接。验证成功后 Hub 会保存凭据并记住主机身份。
3. 已有配置时，密码留空可沿用原密码。若 Hub 提示主机身份变更，先确认连接的是自己的 Sunshine，再在「Sunshine 管理账号」测试连接，勾选「重新确认这台主机」，输入管理密码并保存。

网页保存的管理凭据由 Hub 写入配置目录的 `pairing-settings.json`，权限为 `0600`。文件中包含可供 Hub 调用 Sunshine 的密码，请限制访问及备份权限。已保存密码不会回传给浏览器，测试连接也不会写入密码。

卡片上的「Moonlight PIN」弹窗可以先打开，待配对请求出现后会自动显示。PIN 只在当次请求中传递。

## 管理 Sunshine

在线主机卡片会提示是否等待首次初始化。完成初始化或连接已有账号后，从卡片打开「管理 Sunshine」。

- **应用管理**可新增、重命名、修改启动命令和删除应用。路径和参数按 Sunshine 主机的系统填写，留空可添加桌面项。
- **串流设置**提供自动鼠标开关。「高级设置」可修改最高码率和 HEVC、AV1 支持模式，保存后重启 Sunshine 生效。点主机卡片的「会话占用」可直达「会话管理」。手动结束后，Hub 会短暂等待 Sunshine 确认空闲，再显示结果。普通重启会先检查主机是否空闲。

管理入口与网页配对设置使用同一个 Sunshine 管理账号。

## 网页串流（原生运行）

原生运行 Hub 时，可解压对应系统的网关发布包并为 `web-server` 设置执行权限。以 `HUB_WEB_STREAM_BIN=/绝对路径/web-server` 启动 Hub，网关会随 Hub 启动。网关通过 IPv6 连接 Sunshine 时，请使用从本仓库源码构建的版本。 [网关发布包](https://github.com/MrCreativ3001/moonlight-web-stream/releases/tag/v3.0.2) · [本地网关源码](vendor/README.md)

备份 Hub 数据目录时，一并保存 `web-stream-client/` 和 `web-stream-hosts.json`，即可保留内置网关的配对记录。

### 已有独立网关

已有 `web_stream` 配置时，Hub 继续使用指定的网关。也可手动连接位于同一台部署机的独立网关：

1. 在同一台机器运行 Hub 和网关。将网关绑定到回环地址（例如 `127.0.0.1:8790`），设置 `web_server.url_path_prefix` 为 `/watch`。在解压目录执行 `./web-server --config-path /绝对路径/gateway.json config generate` 可以生成配置。编辑后用同一个 `--config-path` 启动。
2. 打开网关的本机页面 `http://127.0.0.1:8790/watch/`，创建名为 `Hub-Web` 的用户，并允许该账号添加主机。
3. 生成一个私有转发头名，例如运行 `printf 'X-Hub-Stream-%s\n' "$(openssl rand -hex 24)"`。把生成值同时用作网关的 `web_server.forwarded_header.username_header` 和 Hub 的 `web_stream.auth_header`。网关的 `auto_create_missing_user` 设为 `false`。若网关改过默认配对设备名（`roth`），把同一个名称写入 Hub 的 `web_stream.pair_device_name`。将以下配置加到 Hub 的配置文件。

```json
{
  "web_stream": {
    "port": 8790,
    "auth_header": "X-Hub-Stream-0123456789abcdef0123456789abcdef0123456789abcdef"
  }
}
```

重启两个进程后，从 Hub 主机卡片点「启用网页串流 → 开始配对」。Hub 会按 Sunshine 主机 ID 匹配已有网关主机，并保存新配对的映射。原有 `web_stream.hosts` 配置也支持继续使用。

## 使用网页串流

从主机卡片或 Sunshine 管理页点「网页串流」，播放器会在新标签页打开 Desktop。只配置了游戏时，可以直接点「启动应用」。首次使用默认请求 1080p60。点画质按钮可选择分辨率、自定义宽高，或在「更多选项」调整帧率、码率、HDR 和传输方式。Hub 会记住这台主机的选择。Sunshine 地址变更时，可从串流启动页或「启动应用」点「修复网页串流配对」。Hub 会确认新地址属于原主机，并在配对成功后使用新地址。应用列表暂时无法读取时，可以在列表内点「重新读取」。所选应用已从 Sunshine 移除时，可以直接重新选择应用。

重新创建 Docker 容器时，继续挂载同一份 `/data`，Hub 会读取已保存的网页串流配对。如果 Sunshine 拒绝该配对，可从串流启动页点「修复网页串流配对」。

关闭网页串流标签页时，Hub 收到离开通知后会主动关闭该页的 WebRTC 连接。最后一个页面的传输确认结束后，Hub 会留出 5 秒供你重新连接。这个流程适用于 Desktop 和从「启动应用」启动的游戏。浏览器崩溃或断网时，Hub 在连续约 2 分钟收不到页面心跳后，也会检查关联的 WebSocket 或 WebRTC 会话。

Hub 会核对 Sunshine 当前应用与网页串流是否一致，以及网页串流网关的配对是否仍启用。启用多个配对客户端时，Hub 根据本次启动后的 Sunshine 日志检查连接和断开记录，能确认全部断开时才会自动结束。查询临时失败时最多重试两次。日志缺少足够的记录，或显示还有客户端连接时，Hub 会保留会话。

Hub 会在数据目录保存最近的网页会话跟踪。使用同一数据目录重启时，可恢复最近 10 分钟内的记录。清理恢复的会话前，Hub 同样会检查 Sunshine 日志。**结束会话可能关闭游戏，请先保存进度。** 主机卡片会说明会话保留的原因，也可从「管理 Sunshine → 串流设置 → 会话管理」手动结束会话。

点画面上沿的「控制」可切换全屏、查看网络详情或展开「键鼠设置」。第一人称游戏首次选「游戏鼠标」，浏览器会记住这台主机的设置。下次打开串流，点一下画面即可接管鼠标。切换标签页会释放光标，回到串流后再点一下画面恢复。点「桌面鼠标」切回普通操作。游戏鼠标只发送相对位移，浏览器和游戏都可以保持窗口化。

播放器会在浏览器窗口内等比放大到最大，保留整个桌面。画面和窗口比例不同时，较宽或较高的方向会留边。

播放器和 WebSocket 从同一个 Hub 地址访问，支持 HTTP 和 HTTPS。在「画质 → 更多选项」可选择 H.264、H.265、AV1 或自动协商。自动协商按 Sunshine 和浏览器共同支持的编码选择。AV1 支持 WebRTC 和 SDR。HDR 可使用 H.265 Main 10，需浏览器与 Sunshine 都支持。通过 HTTP 使用 H.265 时优先选 WebRTC。通过 WebSocket 使用 H.265 需要浏览器提供 WebCodecs。如果 WebSocket 无法解码所选格式，本次连接会尝试 H.264 和 SDR。成功切换后，播放器的「控制」菜单会显示「已连接 · H.264」。

「省带宽」「均衡」「高画质」会按当前分辨率和帧率填写推荐码率，也可以手动修改。例如 1080p60 对应约 8、12、19 Mbps。网络浮窗显示实际接收的编码。连接失败时，可以在播放器中用 H.264 重试。

外置网页串流网关需要使用本仓库构建的版本，才能读取 Hub 传入的视频编码选择。全屏键盘锁受浏览器安全上下文限制。

在 Windows 被控主机上，连接并保存 Sunshine 管理账号后，从「管理 Sunshine → 串流设置」启用自动鼠标，再启动一次网页串流。首次串流时，Sunshine 会调用 Windows 自带的 PowerShell 准备无窗口探针，可能短暂闪一下。探针准备完成后，后续串流直接启动和停止探针。Desktop 和从「启动应用」直接启动的游戏都支持自动切换，使用原版 Sunshine 即可。

探针读取 Windows 的光标可见性和限制范围。游戏菜单释放远端光标时，窗口模式下可以把鼠标滑出串流画面。返回第一人称后，播放器会尝试自动接管。若持续收不到远端鼠标状态，播放器会释放光标，等状态恢复后继续判断。浏览器要求手势时，点一下画面即可接管。也可以在播放器里手动选择鼠标模式。

探针准备失败时仍可串流，也可以手动切换鼠标模式。在「管理 Sunshine → 串流设置」点「重试」，下次串流时 Hub 会重新准备探针。Hub 确认已准备的探针文件丢失时，也会尝试重新准备。

升级后的首次串流会启动新版探针。Hub 收到新版的第一份有效光标状态，就会在当前串流中使用它。Sunshine 空闲后，Hub 会替换各应用的旧启动命令，并通知探针清理旧文件。交接中断时，后续串流会继续尝试清理。

如果 Sunshine 保留了无人连接的标准 Desktop 会话，而光标探针已停止，Hub 会在网页重新连接前重新启动 Desktop。已有游戏、含自定义命令的 Desktop 或仍有客户端连接的会话可继续使用手动鼠标模式。

画面接收 Esc 时，短按在松开时交给远端，长按约 0.7 秒会释放鼠标，全屏时也会退出全屏。锁定游戏鼠标时，从串流「控制」进入网页全屏并允许键盘锁，可继续区分短按和长按。Edge 等 Chromium 浏览器在 HTTPS 或 localhost 等安全上下文提供键盘锁。普通内网 HTTP 下，浏览器可用 Esc 释放鼠标，F8 会向远端发送 Esc。也可在播放器点「发送 Esc」。 [Chromium 键盘锁文档](https://developer.chrome.com/docs/capabilities/web-apis/keyboard-lock)

为 Hub 使用单独的网关实例，只在其中配对允许 Hub 用户使用的主机。配置文件和网关数据文件应限制为服务用户可读。

桌面鼠标移入串流画面时会隐藏，移出后恢复。「键鼠设置」可切换快捷键处理方式。默认识别被控端系统，转换复制、剪切、粘贴、全选、撤销、查找和保存等常用组合键。远端应用内部使用自己的剪贴板，浏览器或操作系统保留的快捷键仍受浏览器限制。
