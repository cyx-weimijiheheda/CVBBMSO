# Linux 客户端

目标为 x86_64、ARM64 的 GNU/Linux，提供 RPM、DEB 和二进制 tar.gz。构建基线为 Ubuntu 24.04；桌面采集实现覆盖 X11，以及具备 Mutter、KWin、ext-image-copy-capture 或 wlr-screencopy 接口的 Wayland 会话。当前完成情况和待验收项目见 [Linux 测试记录](linux-testing.md)。

Linux 客户端上报 `hello.platform = linux`，投入考试前须部署同一源代码版本的服务端。上游 v1.0.4 服务端仍不识别此值。本地构建和安装不自动部署服务器或修改 GitHub Actions。

## 运行依赖

需要 systemd、polkit 及图形认证代理、nftables、iproute2、GTK 3、WebKitGTK 4.1、PipeWire、GSettings schema。程序以普通用户运行，启动时通过 polkit 请求管理员授权，由受保护的 helper 安装网络守卫；不要用 sudo 启动 GUI。

Ubuntu 24.04 的主要依赖可用以下命令安装，DEB 会声明这些依赖：

```sh
sudo apt install libgtk-3-0t64 libwebkit2gtk-4.1-0 libpipewire-0.3-0t64 \
  libstdc++6 libglib2.0-bin gsettings-desktop-schemas pkexec polkitd \
  nftables systemd iproute2 util-linux
```

Fedora 的 RPM 声明对应的 gtk3、webkit2gtk4.1、pipewire-libs、libstdc++、glib2、gsettings-desktop-schemas、polkit、nftables、systemd、iproute、util-linux 依赖。Plasma 6 会话还需要 `kreadconfig6`，用于读取 KDE 实际生效的配置。Sway、Hyprland 等会话需要自行启动桌面使用的 polkit 图形认证代理；客户端不会以 root 启动浏览器或绕过合成器权限。

## 安装和卸载

取得安装包后先按随包清单验证 SHA-256。已签名发布还应通过可信渠道核对发布公钥指纹，再验证分离签名或签名清单。普通本地构建明确标为未签名，不能当作已认证的正式发布。

RPM 使用 `sudo dnf install ./CVBBMSO-<version>-<arch>.rpm`，DEB 使用 `sudo apt install ./CVBBMSO-<version>-<arch>.deb`。tar.gz 解压后运行 `sudo ./install.sh`，卸载使用同目录的 `sudo ./uninstall.sh`。tar.gz 包含已编译的程序和安装脚本，依赖系统库，不是免依赖的静态便携包。

三种格式使用同一安装位置：`/usr/bin/cvbbmso-client`、`/usr/libexec/cvbbmso-egress`，以及标准的桌面入口、polkit 策略和 systemd 单元目录。更换安装格式前先卸载旧格式。升级、卸载前须关闭活动考试；安装事务用维护标记阻止新会话启动，事务失败后通过包管理器重新配置或重新安装完成恢复。

网络守卫仅管理自己的 nftables 表，保留宿主防火墙原有拒绝。客户端退出、断连时清理；独立的 systemd 定时任务检查 helper 和租约。卸载保留普通用户的录像、考试日志和设备标识，默认数据目录为 `~/.local/share/edu.buaa.accoding.cvbbmso/`，受 XDG 数据目录设置影响。

## 本地构建

从干净提交运行以下命令，输出在 `target/linux-candidate/<arch>/`。地址应与现有监考服务部署一致；当前发布流程使用 `https://cvbbmso.muzermat.online/`。

```sh
export CVBBMSO_SERVER_ORIGIN=https://cvbbmso.muzermat.online/
bash scripts/linux/build-container.sh all
```

可将 `all` 改成 `x86_64` 或 `aarch64`。需要 Podman；在 x86_64 上构建 ARM64 时需要容器引擎支持相应的 QEMU/binfmt 执行。构建环境固定 Rust 1.99.1 和 Tauri CLI 2.12.5，不修改现有 CI。已有完整开发环境也可直接运行 `bash scripts/linux/build.sh`。

每种架构生成三种包、各自的 `.sha256` 和记录源提交、架构、监考 Origin、签名状态的 `candidate.json`。软件 H.264 编码器随程序构建链接，系统 WebKitGTK、glibc 等不打进包内。

## 发布签名

使用已有、受信任的发布密钥，私钥不进入仓库和构建镜像。准备好 GnuPG、rpmsign、rpmkeys 后在本地签署全部产物：

```sh
bash scripts/linux/sign.sh target/linux-candidate FULL_GPG_FINGERPRINT
```

脚本先给 RPM 写入包内签名，再计算最终文件哈希。DEB、tar.gz 和 RPM 均生成 `.asc` 分离签名；统一 `SHA256SUMS` 也有签名。验证使用临时 RPM keyring，不向宿主 RPM 数据库导入发布公钥。指定签名密钥后，签名或验证失败会使流程失败，不会退回未签名成功状态。

安装方需从可信渠道确认 `release-key.asc` 的完整指纹；仅把新生成的公钥随包分发不能自动建立发布者信任。DEB 的直接下载签名须先手动验证；以后若建立 APT 仓库，应另外签署 InRelease/Release 元数据。[APT 签名说明](https://manpages.debian.org/bookworm/apt/apt-secure.8.en.html)

## 兼容性与安装前检查

当前二进制仍以 glibc 2.39 为最低基线，不能在旧 glibc 或 musl 系统上直接运行。RPM/DEB 显式声明该版本下限；打包脚本检查主程序和 helper 的 ELF 符号版本，防止在更新系统上构建后仍错误地标注旧基线。tar 安装器在修改系统前检查 glibc、所需命令和两个程序的动态库，缺失时退出并说明原因。

安装包增加 PipeWire 服务和系统证书依赖。Plasma 5 会话使用 kreadconfig5，Plasma 6 使用 kreadconfig6；版本信息缺失时只在工具不存在的情况下尝试另一个工具，查询失败不会当成没有代理。KConfig 工具作为推荐依赖声明，使用禁用推荐安装或 tar 包时须自行安装与桌面匹配的工具。

客户端在请求管理员授权前检查运行工具和恢复定时器。缺少工具、恢复服务未运行和管理员授权失败分别给出提示。安装了 systemd 软件包但没有以 systemd 启动的系统仍不支持守卫；polkit 图形认证代理需要由桌面会话提供，不能仅靠 pkexec 软件包代替。PipeWire 服务与桌面采集接口也必须实际可用。
