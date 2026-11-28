# 客户端发布

推送 `vMAJOR.MINOR.PATCH` 标签会运行 GitHub Actions 的 `Release` 工作流。标签必须指向 `main` 历史中的提交，版本号必须与 `cvbbmso-client` 的 Cargo 版本一致。CI 通过后，工作流构建 Windows x64 MSI、Apple Silicon DMG 和 Intel DMG，校验全部三个安装包的 SHA-256，然后将安装包和对应的 `.sha256` 文件发布到同一个 GitHub Release。Windows MSI 经过安装和卸载检查，为未签名版本。macOS DMG 使用 Developer ID 签名并通过 Apple 公证。

## GitHub Actions 配置

在仓库的 **Settings → Secrets and variables → Actions → Variables** 设置以下变量。

| 变量 | 值 |
| --- | --- |
| `CVBBMSO_SERVER_ORIGIN` | 监考服务的 HTTPS Origin，例如 `https://monitor.example.org`。可含端口。客户端与 macOS helper 在编译时读取该值。 |
| `CVBBMSO_MACOS_TEAM_ID` | 与 Developer ID Application 证书对应的 Apple Team ID。 |
| `CVBBMSO_MACOS_SIGN_IDENTITY` | Developer ID Application 证书的完整签名标识，例如 `Developer ID Application: Example University (TEAMID1234)`。 |

在 **Settings → Environments** 创建 `release` 环境并添加以下 Secrets。若配置环境的部署标签规则，应允许 `v*`。同一套签名和公证凭据用于两个 macOS 架构。

| Secret | 值 |
| --- | --- |
| `APPLE_CERTIFICATE_BASE64` | 包含 Developer ID Application 证书及私钥的 `.p12` 文件的 Base64。 |
| `APPLE_CERTIFICATE_PASSWORD` | `.p12` 的导出密码。 |
| `APPLE_API_KEY_BASE64` | 用于 `notarytool` 的 App Store Connect 团队 API 私钥 `.p8` 文件的 Base64。 |
| `APPLE_API_KEY_ID` | App Store Connect API Key ID。 |
| `APPLE_API_ISSUER` | App Store Connect API Issuer ID。 |

## 发布与重试

将版本更新合入 `main` 后，为该提交打标签并推送。例如客户端版本为 `0.1.0` 时执行以下命令。

```sh
git tag v0.1.0 <commit-on-main>
git push origin v0.1.0
```

上传期间 Release 保持草稿状态。如果上传中断，可重跑失败的发布 job，工作流会重新上传该草稿的安装包和校验文件。更新监考地址后应重新运行全部 jobs，使三个安装包使用同一份配置。修改已发布客户端的监考地址需要构建并发布新版本。
