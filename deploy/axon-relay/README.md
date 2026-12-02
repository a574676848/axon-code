# Axon Relay 轻量无状态中继部署说明

`axon-relay` 是 Axon 零配置内网穿透的无状态信令与密文盲转发节点。它只在内存中维护活跃节点的 `nodeId -> WebSocket` 路由表与并发限流状态，**不存储任何对话正文、文件或密钥，且无法解密端到端 `Noise_IK` 密文帧**。

## 1. 一行启动（单二进制）

```bash
cargo run --release --locked -p axon-relay -- --bind 0.0.0.0:8443 --udp-reflect-bind 0.0.0.0:3478
```

常用参数：

- `--bind <IP:PORT>`：WebSocket 信令与密文转发监听地址（默认 `0.0.0.0:8443`），健康检查路由为 `GET /health`，接入路由为 `GET /relay/v1/ws`。
- `--udp-reflect-bind <IP:PORT>`：可选轻量 UDP 公网地址反射端口（例如 `0.0.0.0:3478`），帮助两侧采集 `srflx` 候选以尝试 P2P 直连。
- `--max-conns-per-ip <N>`：单源 IP 最大并发连接数（默认 `64`）。
- `--max-sessions-per-host <N>`：单台 Axon 宿主最大并发隧道会话数（默认 `32`）。
- `--max-bytes-per-sec <BYTES>`：单会话每秒盲转发吞吐上限（默认 `8388608`，即 8 MiB/s）。
- `--auth-token-env <ENV_NAME>`：可选环境变量名；设置后连接 `/relay/v1/ws` 时需携带对应 `Authorization: Bearer <token>`。

## 2. Docker Compose 部署

从仓库根目录的 `deploy/axon-relay` 目录启动：

```bash
docker compose up -d --build
```

若需要 `wss://` 公网域名接入，请在部署侧前置标准的反代或 TLS 终止器，并将客户端与 Daemon 配置中的中继地址指向 `wss://<your-relay-host>/relay/v1/ws`。
