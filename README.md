# token-rent-cli

全栈 Rust 编写的轻量级客户端工具，包含消费方 (`consumer-cli`) 与出租方 (`provider-cli`) 两个命令行程序，支持 Linux、macOS 与 Windows。

## 1. 消费方 CLI (`consumer-cli`)

在本地启动 OpenAI / Anthropic 兼容的 HTTP 代理（默认 `127.0.0.1:8787`），供 Claude Code / Codex / OpenCode / Cursor 直接接入。按实际 Token 消耗从账户余额扣费。

```bash
# 首次启动（自动向 Hub 申请 tenant_id，并保存配置到 ~/.token-rent/consumer.json）
consumer-cli --api-key <你的_API_KEY> serve

# 之后在同一台电脑直接启动（自动读取本地配置）
consumer-cli serve

# 换新电脑复用之前的租户 ID
consumer-cli --api-key <你的_API_KEY> --tenant-id <旧的_TENANT_ID> serve

# 查看本地配置与当前租户 ID
consumer-cli config

# 查看余额 / 最近会话消耗 / 快捷充值 / 费用预估
consumer-cli balance
consumer-cli usage
consumer-cli topup --amount 10
consumer-cli estimate --model claude-sonnet-4 --input-tokens 10000 --output-tokens 2000
```

配置 Coding Agent 指向本地代理：
```bash
export ANTHROPIC_BASE_URL=http://127.0.0.1:8787
export OPENAI_BASE_URL=http://127.0.0.1:8787/v1
```

## 2. 出租方 CLI (`provider-cli`)

轻量级异步 WSS 客户端，在隔离目录中按需托管本地 `claude` / `codex` / `opencode` 进程（限制并发数与超时，禁用本地文件工具），空闲时几乎不占资源。

```bash
# 启动出租节点
provider-cli --api-key <你的_API_KEY> serve --backends claude,codex,opencode --max-concurrency 2

# 查看当前账户状态与待提现收益
provider-cli --api-key <你的_API_KEY> status

# 查看最近出租会话的 Token 消耗与收益明细
provider-cli --api-key <你的_API_KEY> earnings

# 申请提现
provider-cli --api-key <你的_API_KEY> withdraw --amount 10 --to <收款账号>
```

## 从源码构建

```bash
cargo build --release -p consumer-cli -p provider-cli
```
