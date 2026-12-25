# Token Rent — Decentralized Coding Agent Capacity Marketplace (Rust + Cloudflare)

全栈 Rust 实现的算力 Token 外租网络：
- **中心化服务 (`crates/hub`)**：Cloudflare Workers + Durable Objects (WebSocket Hibernation) + D1 (SQLite)。
- **出租方 CLI (`crates/provider-cli`)**：轻量异步 WSS 客户端，以低资源、无状态沙箱方式托管本地 `claude` / `codex` / `opencode` CLI 进程。
- **用户侧 CLI (`crates/consumer-cli`)**：本地暴露 OpenAI (`/v1/chat/completions`) 与 Anthropic (`/v1/messages`) 兼容 HTTP 服务，供 Coding Agent 直接接入。
- **公共协议与分账引擎 (`crates/protocol`)**：Phase 1 采用**按量充值直分**（整数 micro-USD 精确结算 + 节点质量系数 $Q_p \in [0.85, 1.05]$）。

## 快速验证（本地 Rust Workspace）

```bash
cargo test
```

## 运行示例

### 1. 启动出租方 CLI（托管本地 claude / codex / opencode）
```bash
cargo run -p provider-cli -- \
  --hub-url wss://token-rent-hub.workers.dev/ws/provider \
  --api-key prov_xxx \
  --backends claude,codex,opencode \
  --max-concurrency 2
```

### 2. 启动用户侧 CLI（暴露本地 HTTP 代理）
```bash
cargo run -p consumer-cli -- \
  --listen 127.0.0.1:8787 \
  --hub-url https://token-rent-hub.workers.dev \
  --api-key cons_xxx
```

然后让 Coding Agent 指向本地端口：
```bash
export ANTHROPIC_BASE_URL=http://127.0.0.1:8787
export OPENAI_BASE_URL=http://127.0.0.1:8787/v1
```

### 3. 部署中心化服务到 Cloudflare
```bash
cd crates/hub
npx wrangler d1 create token-rent-db
# 将返回的 database_id 填入 wrangler.jsonc
npx wrangler d1 migrations apply token-rent-db --remote
npx wrangler deploy
```
