# Storage 本地 TLS 测试证书

供本 package 的 S3 HTTPS 测试使用。`ca.pem` 是测试信任根，`server.pem` 仅授权 DNS `localhost`；`wrong-ca.pem` 是无关信任根。证书有效期从 2026-10-01 到 2046-09-26，到期前需重新签发。`server-key.pem` 是公开测试私钥，仅供回环地址上的测试服务使用。

测试不修改操作系统证书库，也不需要安装 OpenSSL。证书离线生成；服务端通过 rustls 的 PEM 解析读取这些固定文件。重新生成时，CA 设置 `CA:TRUE` 和 `keyCertSign,cRLSign`；叶证书设置 `CA:FALSE`、`digitalSignature,keyEncipherment`、`serverAuth`、`subjectAltName=DNS:localhost`。CA 私钥与 CSR 不提交。
