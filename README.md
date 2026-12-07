# Sunshine Hub

Sunshine Hub 是一个自托管的 Sunshine 主机管理面板，支持自动发现、PIN 配对和网页串流。打开面板即可查看主机当前的连接地址、编辑 Sunshine 应用和串流设置，也可以通过串流网关在浏览器里控制桌面。异地访问可以使用已有的组网或子网路由。

安装 Hub 后即可使用主机发现、配对和管理功能。使用浏览器串流时，还需按[网页串流](#网页串流原生运行)配置独立的网关。自动鼠标目前面向 Windows 被控主机，切换效果取决于游戏和浏览器。

## 项目功能

| 功能 | 用法 |
| --- | --- |
| 自动发现主机 | Hub 在 Sunshine 所在局域网监听 mDNS，并用指定网段扫描兜底。IP 变化后，Hub 按 Sunshine 的主机 ID 更新原记录并保留别名。 |
| 手动添加主机 | 输入 IPv4 或 DNS 主机名，可选填自定义端口和显示名称。 |
| 查看状态和连接地址 | 主机卡片显示空闲、会话占用或离线，并提供可直接填入 Moonlight 的连接地址。 |
| 网页串流 | 启用网关后，从主机卡片点「网页串流」进入桌面。播放器内的「网络」可查看两段往返延迟和主机侧延迟波动，并在 WebSocket 串流时显示浏览器实际接收的视频码率和帧率。 |
| Hub 登录 | 首次设置时创建账号。登录后可在网页修改用户名和密码。 |
| 在网页完成 PIN 审批 | 先在 Moonlight 发起配对，再回 Hub 选择待配对设备、输入四位 PIN。弹窗会自动刷新请求，并显示 Sunshine 返回的结果。 |
| 管理 Sunshine | 连接管理账号后，从主机卡片打开「管理 Sunshine」，编辑应用列表、码率上限和 HEVC / AV1 设置。 |
| 配置和诊断配对接口 | 在网页输入 Sunshine 管理账号和密码即可启用配对。卡片分别显示主机状态和最近一次配对接口检测结果。 |

## 界面预览

截图取自当前版本，主机、地址和配对请求均为演示数据。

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

异地使用时，现有网络需要同时打通浏览器到 Hub 的访问，以及 Moonlight 到 Sunshine 串流端口的访问。配对接口检测验证的是 Hub 到 Sunshine 管理接口的连接，串流可达性以 Moonlight 实际连接为准。

## 第一次使用

1. 在 Sunshine 所在的局域网启动 Hub，并在浏览器打开面板。
2. 等待主机出现，或点「新增主机」输入地址。在主机卡片点「初始化 Sunshine」或「连接 Sunshine」，按[网页配对设置](#在网页配置)验证并保存该主机的 Sunshine 管理凭据。
3. 复制卡片上的连接地址，在 Moonlight 里手动添加主机。点开主机，等 Moonlight 显示四位 PIN。
4. 回 Hub 点「PIN 配对」，选中刚才发起请求的设备，输入 PIN，再点「批准配对」。看到成功提示后，回到 Moonlight 开始串流。

## Docker 部署

### 从镜像首次启动

在 Sunshine 所在局域网的 Linux 主机或 NAS 上运行。镜像发布后，将第一行替换成实际的 GHCR 镜像地址。也可以先在项目目录运行 `docker build -t sunshine-hub:local .`，再把第一行设为 `IMAGE=sunshine-hub:local`。

```sh
IMAGE=ghcr.io/owner/sunshine-hub:latest
docker run -d --name sunshine-hub --restart unless-stopped \
  --network host -v moonlight-hub:/data "$IMAGE"
```

1. 在可信局域网打开 `http://部署机IP:8080`。在首次设置页创建 Hub 账号。远程首次设置需要输入 `docker logs sunshine-hub` 显示的验证码，本机通过 `localhost` 打开时可直接创建。
2. 首次设置默认自动识别部署机的局域网。点「保存并发现主机」后，Hub 开始用 mDNS 和扫描发现 Sunshine。通过路由访问的其他网段可以手动补充。
3. 在主机卡片复制地址并配置配对。网页提交 Sunshine 管理密码的访问方式见[配对设置](#在网页配置)。

组网由你现有的网络负责。命名卷 `moonlight-hub` 保存首次设置、Hub 登录信息、主机记录和配对设置。从 Python 版升级到 Rust 版时，用同一个卷重建容器即可继续使用原配置、登录信息、主机别名和配对设置。使用 Compose 的部署继续挂载原来的 `data/` 目录。若 `8080` 已占用，可在首次启动时用 `-e HUB_SETUP_PORT=其他端口` 指定端口。

### 使用 Compose 自定义部署

需要挂载自己的配置文件或调整运行账号时，可使用仓库里的 Compose 文件。容器使用宿主机网络接收内网 mDNS，并自动识别宿主机网段。

```sh
umask 077
mkdir -p data
cp -n hub.example.json data/hub.json
cp -n .env.example .env
id -u
id -g
```

1. 示例配置默认监听 `127.0.0.1:8080`。要从其他设备打开网页，将 `data/hub.json` 中的 `bind` 改为这些设备可达的宿主机 IPv4 地址。首次打开时按向导创建账号。
2. 在 `.env` 中把 `HUB_UID` 和 `HUB_GID` 填成拥有 `data/` 目录的非 root 用户的 UID 和 GID。确保该用户可读配置、可写目录。HTTPS 的证书和私钥可放在 `data/`，配置中的相对路径以此目录为基准。
3. 从本地源码构建并启动：

```sh
docker compose up -d --build --wait
docker compose logs -f hub
```

配置文件、主机记录和网页保存的配对设置都留在 `data/`。容器重建后会继续使用这些文件。

### GitHub Actions 与镜像升级

推送到 `main` 后，[Docker 工作流](.github/workflows/docker.yml)会运行单测和容器兼容性检查，通过后把 `linux/amd64` 和 `linux/arm64` 镜像发布到 `ghcr.io/<账号或组织>/<仓库>`。`latest` 和 `main` 指向同一次构建，`sha-<提交 SHA>` 可锁定具体提交。推送 `v1.0.0` 这样的 Git 标签会发布对应版本。面向 `main` 的 Pull Request 会运行同一套检查。发布使用 Actions 提供的 `GITHUB_TOKEN`。

镜像发布后，把 `.env` 里的 `HUB_IMAGE` 改为你的 GHCR 镜像，例如 `ghcr.io/owner/sunshine-hub:latest`，然后运行：

```sh
docker compose pull
docker compose up -d --no-build --wait
```

私有镜像需先在部署机登录 GHCR。运行时密码、私钥和 `data/` 只保留在部署机。以上配置不会进入仓库或镜像构建上下文。

## 从源码启动

需要 Rust 1.85 或更新版本。

```sh
cp hub.example.json hub.json
cargo run --locked --release -- --config hub.json
```

示例配置自动识别本机局域网，并监听 `127.0.0.1:8080`。首次从本机打开面板时，在向导创建 Hub 账号。已有本机模式的部署可以在配置中添加 `"managed_access": true` 来启用登录。

登录后可以从页头打开「Hub 账号」，修改用户名或密码。只改用户名时，新密码留空即可。账号修改后需要重新登录，密码以哈希形式保存到 `hub-access.json`。已有部署可以用原账号登录，修改后由网页设置接管。

浏览器登录有效期为 8 小时，退出登录会立即撤销该浏览器的会话。脚本可以继续使用 HTTP Basic Auth 和原有的 `X-Hub-Request: 1` 请求头。

要从其他设备访问，将 `bind` 改为这些设备可达的 Hub IPv4 地址。跨设备访问时推荐使用 HTTPS，可配置 Hub 自己的证书，也可在 Hub 前接 HTTPS 反向代理。使用同机反向代理时，让 Hub 监听 `127.0.0.1`，启用 `trust_loopback_proxy`，并让代理保留原始 Host 和 Authorization，覆盖 `X-Forwarded-Proto` 为 `https`。

```json
"tls": {"cert": "hub-fullchain.pem", "key": "hub-key.pem"}
```

客户端需要能够访问 Sunshine 的 GameStream 端口。Sunshine 管理端口只需让 Hub 访问。如果路由端显式配置了地址转换，可通过 `mappings` 让卡片使用转换后的连接地址，例如：

```json
"mappings": {"192.168.1.0/24": "10.1.1.0/24"}
```

## 发现与新增

- Hub 启动时扫描配置的网段，每 60 秒重新扫描 GameStream HTTP 默认端口 `47989`。支持在页面手动触发。IPv4 网段总地址数上限为 4096。
- mDNS 在 Hub 所在的局域网监听 `_nvstream._tcp.local.`。多网卡机器可用 `mdns_interfaces` 指定 Hub 的内网网卡 IPv4 地址，例如 `["192.168.1.10"]`。
- 首页「发现状态 → 发现设置」可以启停 mDNS 和定时扫描。保存后立即生效，浏览器也会显示当前使用的网段。
- 在页面点「新增主机」可填 IPv4 或 DNS 名称、自定义 GameStream HTTP 端口和显示名称。使用相同 Sunshine 主机重新添加，可更新保存的地址和别名。
- 在「管理 Sunshine → 编辑名称」可以修改主机显示名称。留空使用 Sunshine 主机名。离线或未连接管理账号时，从「主机详情」编辑。
- 在「管理 Sunshine」右下角点「删除主机」，可以清除 Hub 保存的地址、别名、网页保存的 Sunshine 管理凭据和当前浏览器记住的分辨率。离线或未连接管理账号时，从「主机详情」删除。扫描和 mDNS 可以重新发现这台主机。
- Hub 用 Sunshine 的 `uniqueid` 合并记录，换 IP 后保留别名。最近 90 秒内无法确认的主机显示为离线。状态文件默认是配置目录里的 `hosts.json`，也可指定 `state_file`。
- 在「发现状态 → 发现设置」可以启停局域网广播、定时扫描和「自动识别局域网」。自动模式跟随部署机的活动私有 IPv4 网卡，可在「扫描网卡」选择一张或使用所有可用网卡。选中的网卡离线时，扫描继续使用手动补充的网段。大于 `/20` 的直连网段默认使用包含网卡地址的 `/24`。通过路由访问的其他网段可填入 `networks`，有地址映射时也要包含映射的原网段。手动添加的私有 IPv4 主机可独立于扫描范围访问，也可填能由 Hub 解析的 DNS 主机名。

## Sunshine 配对设置

Hub 使用 Sunshine 支持待配对列表和 `pairing_id` 的 PIN API，对照版本为 `v2026.914.233613`。

### 在网页配置

1. 在可信局域网中打开 Hub，从主机卡片点「初始化 Sunshine」或「连接 Sunshine」。已有管理账号时，可从「管理 Sunshine」进入「管理账号」。
2. 如果 Sunshine 正在等待首次设置，Hub 会显示「初始化 Sunshine」。填写要创建的账号、密码和确认密码，点「创建账号并启用配对」。如果已有账号，输入现有管理凭据后点「验证并保存」，也可以先测试连接。验证成功后 Hub 会保存凭据并记住主机身份。
3. 已有配置时，密码留空可沿用原密码。若 Hub 提示主机身份变更，先确认连接的是自己的 Sunshine，再在「配对设置」测试连接，勾选「重新确认这台主机」，输入管理密码并保存。

网页提交管理密码需要 Hub 本机的回环页面或 HTTPS。如果 HTTPS 由同机反向代理终止，请让 Hub 监听 `127.0.0.1`，将 `trust_loopback_proxy` 设为 `true`，并让代理保留原始 Host 和 Authorization、覆盖 `X-Forwarded-Proto` 为 `https`。这样远程浏览器能通过 HTTPS 配置配对。

网页保存的管理凭据由 Hub 写入配置目录的 `pairing-settings.json`，权限为 `0600`。文件中包含可供 Hub 调用 Sunshine 的密码，请限制访问及备份权限。已保存密码不会回传给浏览器，测试连接也不会写入密码。

「PIN 配对」弹窗可以先打开，待配对请求出现后会自动显示。PIN 只在当次请求中传递。

## 管理 Sunshine

在线主机卡片会提示是否等待首次初始化。完成初始化或连接已有账号后，从卡片打开「管理 Sunshine」。

- **应用列表**可新增、重命名、修改启动命令和删除应用。路径和参数按 Sunshine 主机的系统填写，留空可添加桌面项。
- **串流设置**提供自动鼠标开关。「高级设置」可修改最高码率和 HEVC、AV1 支持模式，保存后重启 Sunshine 生效。「会话管理」提供结束会话和重启操作，普通重启会先检查主机是否空闲。

管理入口需要 HTTPS 或在 Hub 本机访问，与网页配对设置使用同一个管理账号。

## 网页串流（原生运行）

网页串流使用独立的 [Moonlight Web Stream](https://github.com/MrCreativ3001/moonlight-web-stream/releases/tag/v3.0.2) 网关。网关与 Sunshine 配对，Hub 在同一个地址提供播放器。macOS 和 Linux 可以使用对应的原生发布包。

1. 在同一台机器运行 Hub 和网关。将网关绑定到回环地址（例如 `127.0.0.1:8790`），设置 `web_server.url_path_prefix` 为 `/watch`。在解压目录执行 `./web-server --config-path /绝对路径/gateway.json config generate` 可以生成配置。编辑后用同一个 `--config-path` 启动。
2. 打开网关的本机页面 `http://127.0.0.1:8790/watch/`，创建名为 `Hub-Web` 的用户，添加 Sunshine 并完成网关自己的配对。在网关打开 Desktop 时，播放地址里的 `hostId` 是网关用的数字主机 ID。
3. 生成一个私有转发头名，例如运行 `printf 'X-Hub-Stream-%s\n' "$(openssl rand -hex 24)"`。把生成值同时用作网关的 `web_server.forwarded_header.username_header` 和 Hub 的 `web_stream.auth_header`。网关的 `auto_create_missing_user` 设为 `false`，并继续只监听回环地址。将以下配置加到 Hub 的配置文件，`hosts` 的键是 Hub 卡片「主机详情」中的 Sunshine 主机 ID，值是上一步取得的数字 ID。

```json
{
  "web_stream": {
    "port": 8790,
    "auth_header": "X-Hub-Stream-0123456789abcdef0123456789abcdef0123456789abcdef",
    "hosts": {
      "此处填入卡片中的Sunshine主机ID": 123456789
    }
  }
}
```

重启两个本机进程。从 Hub 主机卡片或 Sunshine 管理页点「网页串流」，播放器会在新标签页打开 Desktop。首次使用默认请求 1080p60。点旁边的分辨率按钮选档位或填写宽高，保存的选择会用于这台主机下次开始的串流。

Sunshine 只启用了 Hub 网关这一个配对客户端时，关闭最后一个正在观看的 Desktop 页面会在约 5 秒后结束会话。短时间内刷新或重新打开页面会保留会话。多个配对客户端的主机可以从「管理 Sunshine → 串流设置」手动结束会话。

点画面上沿的「控制」可切换全屏、查看网络详情或展开「键鼠设置」。第一人称游戏首次选「游戏鼠标」，浏览器会记住这台主机的设置。下次打开串流，点一下画面即可接管鼠标。切换标签页会释放光标，回到串流后再点一下画面恢复。点「桌面鼠标」切回普通操作。游戏鼠标只发送相对位移，浏览器和游戏都可以保持窗口化。本机接入可在网关的用户角色设置里将视频编解码器设为 H.264、渲染方式设为 Canvas、传输设为 WebSocket。WebSocket 通过 Hub 的现有 HTTP/HTTPS 地址转发。

在 Windows 被控主机上，连接并保存 Sunshine 管理账号后，从「管理 Sunshine → 串流设置」启用自动鼠标，再开一次 Desktop 串流。Sunshine 会临时启动系统自带的 PowerShell，读取光标可见性和限制范围。Hub 根据该状态尝试在游戏相对位移和桌面指针之间切换。游戏菜单释放远端光标时，窗口模式下可以把鼠标滑出串流画面。返回第一人称后，播放器会尝试自动接管。浏览器要求手势时，点一下画面即可接管。如果游戏的菜单和视角切换识别不准，可以关闭自动鼠标，在播放器里手动选择鼠标模式。

在支持键盘锁的浏览器中，从串流「控制」进入全屏后，短按 Esc 会交给远端，长按 Esc 可以释放鼠标并退出全屏。窗口模式保留浏览器的 Esc 解锁行为。

为 Hub 使用单独的网关实例，只在其中配对允许 Hub 用户使用的主机。配置文件和网关数据文件应限制为服务用户可读。通过其他设备访问时使用 HTTPS，从同一个 Hub 地址打开网页播放器。

桌面鼠标移入串流画面时会隐藏，移出后恢复。「键鼠设置」可切换快捷键处理方式。默认识别被控端系统，转换复制、剪切、粘贴、全选、撤销、查找和保存等常用组合键。远端应用内部使用自己的剪贴板，浏览器或操作系统保留的快捷键仍受浏览器限制。
