# 网页串流网关源码

Sunshine Hub 的 Docker 镜像从下列目录构建网关。两份上游均采用 GPL-3.0-or-later，原始许可证随源码和镜像分发。

| 组件 | 上游版本 | 本地源码 | 许可证 |
| --- | --- | --- | --- |
| Moonlight Web Stream | [v3.0.2 · cb3de88](https://github.com/MrCreativ3001/moonlight-web-stream/tree/cb3de8864b12b43f7904967e64c24392a7fc44f2) | [moonlight-web-stream](moonlight-web-stream/) | [LICENSE](moonlight-web-stream/LICENSE) |
| Moonlight Common Rust | [62bf857](https://github.com/MrCreativ3001/moonlight-common-rust/tree/62bf8579166fd2e934b23924b2765114ab5c18e6) | [moonlight-common-rust](moonlight-common-rust/) | [LICENSE](moonlight-common-rust/LICENSE) |

Hub 于 2026-12-08 将网关的 Rust 与 WebAssembly 构建指向本地 Moonlight Common Rust，并修正了 GameStream HTTP 请求中的 IPv6 地址格式。网页网关将 GameStream 401 转为配对修复状态，Hub 据此显示重新配对入口。WebRTC 通过可靠的按键通道发送 Esc 的按下与松开事件。WebSocket 的 H.264 播放器从整帧识别 IDR，缺少 IDR 时向主机请求新的关键帧。编码协商会核对浏览器能力、Sunshine 的编码能力和 HDR 设置。Rust 串流实现可通过 GameStream 请求 AV1，并由网关通过 WebRTC 发送。源码保留了当前构建所需的 Rust、网页和绑定文件。

在仓库根目录运行 `docker build -t sunshine-hub:local .` 即可构建。Dockerfile 会编译 Rust 网关、生成 WebAssembly 和浏览器资源。构建需要可用的基础镜像、Cargo 和 npm 依赖源。发布镜像的源标签和 Git 提交可用于查找匹配的源码。

## 升级网关

1. 选定 Moonlight Web Stream 的新版本，查看它的 `Cargo.toml` 和 `ubrn.config.yaml`，确认 Rust 网关和网页绑定使用的 Moonlight Common Rust 版本。将对应提交的源码和许可证更新到上表的两个目录。
2. 将网关 `Cargo.toml` 的依赖和 `ubrn.config.yaml` 的绑定目录都指向本地 `../moonlight-common-rust`，同步更新网关的 `Cargo.lock`。确认 `package.json` 从本地生成绑定，并保留 `npm run build` 的构建入口。
3. 检查新版本能否直接处理 IPv6 主机地址。若仍需 Hub 的修复，保留网关 `src/app/user.rs` 的注册逻辑，以及 Moonlight Common Rust 中 `src/http/client/mod.rs`、`src/high/tokio.rs`、`src/high/std.rs` 的地址拼接修复。检查 `src/app/mod.rs` 的 GameStream 401 状态映射和 `web/stream/transport/webrtc.ts` 的 Esc 转发。
4. 按新版本要求检查 Dockerfile 中的 Rust、Node 和 `wasm-bindgen-cli` 版本。让 `wasm-bindgen-cli` 与 `Cargo.wasm.toml` 中的 `wasm-bindgen` 版本一致，再更新 Dockerfile 的网关来源标签、项目 README 和上表的提交记录。
5. 构建镜像并运行仓库的 [Docker 工作流](../.github/workflows/docker.yml)。用已有数据卷确认配对记录可以读取、播放器可以加载。涉及地址处理时，再用 IPv6 主机验证配对和串流。
