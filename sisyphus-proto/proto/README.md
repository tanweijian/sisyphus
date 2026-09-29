# Agent/Server 通信契约

- `channel.proto`：双向流、消息封装和双方共用的握手、版本类型。
- `a2s.proto`：Agent 发往 Server 的消息。
- `s2a.proto`：Server 发往 Agent 的消息。

三个文件使用同一个 `sisyphus.v1` package，生成后的 Rust 类型仍在同一个模块中。
