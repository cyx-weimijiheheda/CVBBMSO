# 客户端发布

推送 `vMAJOR.MINOR.PATCH` 标签会运行 GitHub Actions 的 `Release` 工作流。标签必须指向 `main` 历史中的提交，版本号必须与 `cvbbmso-client` 的 Cargo 版本一致。CI 通过后，工作流构建 Windows x64 EXE 安装包、Apple Silicon DMG 和 Intel DMG，校验全部三个安装包的 SHA-256，然后将安装包和对应的 `.sha256` 文件发布到同一个 GitHub Release。

Windows 安装包文件名为 `CVBBMSO_<版本>_x64-setup.exe`，未经签名。安装检查确认应用目录不含 PDB 调试文件。macOS 安装包文件名为 `CVBBMSO-<版本>-<目标架构>.dmg`。包内 App 和 helper 在移除符号后使用 ad hoc 签名，未经 Apple 公证。Gatekeeper 可能阻止首次启动。参见 [macOS 客户端部署](macos-client.md#考前启动)。

## GitHub Actions 配置

在仓库的 **Settings → Secrets and variables → Actions → Variables** 设置 `CVBBMSO_SERVER_ORIGIN`，值为监考服务的 HTTPS Origin，可含端口，例如 `https://monitor.example.org`。客户端与 macOS helper 在编译时读取该值。发布流程无需 Apple 证书或公证凭据。

## 发布与重试

将版本更新合入 `main` 后，为该提交打标签并推送。例如客户端版本为 `0.1.0` 时执行以下命令。

```sh
git tag v0.1.0 <commit-on-main>
git push origin v0.1.0
```

上传期间 Release 保持草稿状态。如果上传中断，可重跑失败的发布 job，工作流会重新上传该草稿的安装包和校验文件。更新监考地址后应重新运行全部 jobs，使三个安装包使用同一份配置。修改已发布客户端的监考地址需要构建并发布新版本。
