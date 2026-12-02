# axon-push-relay 部署说明

`axon-push-relay` 是 Axon 移动端系统推送的轻量无状态转发服务，仅持有 APNs 与 FCM v1 上游投递凭据并在内存中执行源 IP 限流，不落盘任何设备令牌、会话内容或消息正文。

## 一键启动

```bash
export AXON_PUSH_RELAY_TOKEN="replace-with-random-token"
export AXON_PUSH_APNS_TOPIC="com.axoncraft.mobile"
export AXON_PUSH_APNS_TOKEN="replace-with-apns-provider-jwt"
export AXON_PUSH_FCM_PROJECT_ID="your-firebase-project-id"
export AXON_PUSH_FCM_TOKEN="replace-with-fcm-oauth-token"

docker compose -f deploy/axon-push-relay/docker-compose.yml up -d --build
```

## 接口说明

- `GET /health`：返回中继健康状态以及 APNs / FCM 凭据是否已加载。
- `POST /push/v1/send`：先按源 IP 限流再校验 Bearer 鉴权令牌（默认强制从 `AXON_PUSH_RELAY_TOKEN` 加载，仅限本机隔离测试可通过 `--allow-unauthenticated` 显式放开），随后将推送消息无状态转发给 APNs（`/3/device/<token>`）或 FCM HTTP v1（`/v1/projects/<project>/messages:send`）。

## 本机 Daemon 对接

1. 在中继前方配置 HTTPS 反向代理。
2. 在运行 Axon Daemon 的机器上写入环境变量（例如用户级 env 文件）保存与 `AXON_PUSH_RELAY_TOKEN` 一致的值。
3. 执行配置命令启用推送并指向中继地址：

```bash
axon config set remote.push.enabled true
axon config set remote.push.relay_url https://push.example.com
axon config set remote.push.relay_token_env AXON_PUSH_RELAY_TOKEN
```
