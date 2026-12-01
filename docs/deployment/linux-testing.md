# Linux 适配验证记录

本分支包含 Linux 实现与打包脚本，目前不是已完成桌面验收的正式发布。

## 已完成

在 x86_64 Ubuntu 24.04 容器中使用固定 Rust 1.99.1、GTK 3、WebKitGTK 4.1、PipeWire 开发库验证：

- `cargo fmt --all -- --check` 通过。
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` 通过。
- `cargo test --workspace --all-features` 通过，共 378 项测试。
- Linux 构建、签名及安装脚本通过 shell 语法检查，打包 Python 脚本通过语法解析。
- x86_64 的 Release 主程序与 helper 已构建，RPM、DEB、二进制 tar.gz 已生成。RPM 已检查架构、依赖、文件权限、桌面入口、安装脚本及摘要；尚未安装或启动验收。
- Fedora KDE Wayland 本机采集探针已成功取得内置屏幕帧，不保存图像、不启动考试或网络守卫。修复了 KWin 广告协议版本 6、生成客户端仅支持版本 4 时错误绑定高版本而产生 `Malformed Wayland message` 的问题。此检查不代表持续录制、多屏和恢复验收完成。
- Fedora KDE Wayland 通过公开 Recorder 接口完成一次十秒真实屏幕采集，封存四个 MKV 分片并合并为 H.264 MP4（576×360、10.4 秒）。ffprobe 可识别，FFmpeg 全片解码通过，抽帧确认存在真实桌面画面；不代表完整考试、多屏或断流恢复已验收。视频仅保存在本地忽略的 target 目录，不提交仓库。

可用 `capture_record` 示例重复短时录像，在普通桌面用户的会话中执行：

```sh
CVBBMSO_CAPTURE_DIR=/tmp/cvbbmso-record-test cargo run -p cvbbmso-recorder --example capture_record
```

输出目录必须不存在，示例录制十秒后自动封存并合并，打印 `final.mp4` 路径。仅调用录制接口，不连接监考服务器或安装网络守卫。再次运行时使用新目录。

构建期监考 Origin 使用 `https://cvbbmso.muzermat.online/`。测试未修改开发宿主的防火墙、路由或代理，未部署在线服务端。单元测试和编译通过不代表真实桌面采集或网络隔离已经验收。

## 尚待完成

- GNOME、Plasma、Sway、Hyprland、niri 及 X11 的真实采集验收，包括多屏、缩放、旋转、断流和恢复。
- 独立网络命名空间中的 nftables 隔离、helper 身份校验、崩溃及租约恢复验证。
- aarch64 的 RPM、DEB、二进制 tar.gz 实际构建，以及两架构的安装、升级、卸载和运行依赖验收。
- 使用测试密钥验证签名流程；正式发布密钥尚未接入。

不修改 CI。Linux 客户端使用新增的 `hello.platform = linux`，正式使用前需要同步部署支持该值的服务端。

## 迁移到上游 v1.0.4

以 BUAA-OJ/CVBBMSO 的 `d190452` 为基线迁移 Linux 支持，保留上游网络健康探测重试、错误提示文案、Windows EXE 安装器及 CI 更新。文案冲突采用上游内容，另加入 Linux 录屏错误。

迁移后固定 Rust 1.99.1 的全工作区严格 Clippy 和 380 项测试通过，格式检查通过。Linux 改动不覆盖上游 `.github/` 内容。之前的真实桌面短录像和打包记录属于迁移前验证，不能替代新基线的完整桌面验收。

迁移后 v1.0.4 的 x86_64 Release RPM、DEB、tar.gz 已实际构建，三份产物摘要验证通过，RPM 内部摘要检查通过。构建目录同时保留 v1.0.3 时，脚本仅选取当前版本，并只将当前版本的三份产物写入 candidate.json；安装和桌面流程仍待新版本实测。

## 运行兼容性补强

新增 Plasma 5/6 工具选择测试，Rust 全工作区共 381 项测试通过，严格 Clippy 和格式检查通过。另有两组安装器 ABI 回归测试，覆盖旧 glibc、有效基线、更新版本和无法识别的版本，不执行系统修改。

RPM/DEB 声明 glibc 2.39 下限、PipeWire 服务、系统证书和 KConfig 推荐依赖。RPM 使用原生 `libc.so.6(GLIBC_2.39)(64bit)` 能力名，不能把 `glibc >= 2.39` 作为未解析的名称传给打包器。构建流程读取包头，拒绝被错误编码为名称的版本表达式。tar 安装前检查工具、ABI 和动态库；新增客户端运行工具、恢复定时器及授权失败提示。尚未在 Plasma 5 实机或缺少认证代理的桌面上验收，不能将构建和测试结果视为所有发行版可用的证明。

RPM 依赖回归覆盖错误的名称表达式、合法 ABI 能力及 rich dependency；安装器与 RPM 检查共四组 Python 测试。旧包中的 `glibc >= 2.39` 虽能通过摘要验证，却不能被 DNF 解析为真实版本条件，因此仅检查 `rpm --requires` 的显示文本不足以证明依赖有效。
