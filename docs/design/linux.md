# Linux 客户端契约

本文定义 Linux 适配的目标契约；支持状态以构建和桌面验收记录为准，不表示各项已经实现。

## 平台与产物

- x86_64、aarch64，GNU/Linux，构建基线 Ubuntu 24.04，运行依赖 systemd、polkit、nftables、GTK 3、WebKitGTK 4.1；Wayland 流式采集依赖 PipeWire。
- 各架构生成 RPM、DEB、二进制 tar.gz 和 SHA-256。tar.gz 包含安装、卸载脚本，不捆绑 glibc 和 WebKitGTK。
- 打包必须设置有效的构建期 `CVBBMSO_SERVER_ORIGIN`，本阶段不修改 CI 和发布流程。
- `hello.platform` 新增 `linux`。Linux 客户端投入考试前须同步部署本分支构建的服务端，上游 v1.0.4 服务端仍不识别该值；不增加旧服务端兼容分支。

## 用户会话检查

代理检查在普通用户上下文进行，helper 不代替用户读取环境、GSettings 或 KDE 配置。HTTP/HTTPS/ALL_PROXY 大小写形式任一非空即阻断，NO_PROXY 不抵消。GNOME 读取有效 GSettings 模式；关闭模式忽略残留地址，PAC 不执行。KDE 使用 KConfig 工具解析 kioslaverc 的覆盖规则，不手工解析单个文件。WebKitGTK 可读取的 GSettings 在其他桌面也检查。必要来源读取失败返回 Unknown，缺少不适用的配置不自动视为失败。

VPN 检查读取内核 IPv4/IPv6 全部路由表及接口类型，覆盖策略表中的默认及拆分默认路由。空闲隧道、普通私网路由、Docker 网桥不阻断。网络服务按实际运行的 NetworkManager、networkd、resolved 和直接配置读取，DNS stub 与上游解析器分开处理。

环境检查保持只读，有输出上限、执行期限和取消清理。沿用现有三秒运行期检查及 restricted 行为；守卫校验失败结束活动考试。记录错误类别，不记录代理密码、Cookie 或完整敏感配置。

## 显示器与录屏

X11 使用 XRandR 定位与共享内存采集。Wayland 支持 Mutter、KWin、ext-image-copy-capture、wlr-screencopy，不把 XWayland 当成完整桌面来源。有主屏标记则录主屏，没有时在入场时绑定 Accoding 窗口所在屏幕，考试期间不随窗口移动切换。无法确定显示器或无法取得画面时禁止入场。

无音频、隐藏指针；按实际帧缓冲区的像素尺寸、stride、旋转和格式读取，不以逻辑坐标推算字节数。OpenH264 软件编码复用最高 360p、分片、恢复及 MP4 合并契约。显示器移除、采集断流和尺寸改变进入现有故障恢复流程。

## 权限与守卫

GUI 以普通用户运行，固定受保护 helper 经 polkit 授权获得 root。helper 核对调用者进程、用户及程序安装路径，只接受固定业务操作。独立 nftables inet 表处理 IPv4/IPv6，事务更新，保留宿主拒绝，不无条件放行 established 连接。仅清理项目自身对象。

退出先封存录像再清理规则，helper 监视客户端；systemd 恢复任务每分钟检查十五分钟租约，最多五分钟续期。安装、升级和卸载共用锁，活动会话期间禁止替换程序，恢复失败保留诊断并返回错误。

## 验收

环境与规则解析使用确定性样本，网络隔离用独立命名空间；不修改开发宿主的代理、路由和防火墙。真实桌面覆盖 GNOME、Plasma、Sway、Hyprland、ext-image-copy 及 X11，多屏、缩放、旋转、锁屏、断流和重启。两架构三格式分别验证文件、依赖、权限和安装生命周期。编译、模拟测试与真实桌面验收分开记录。

## 运行兼容性

打包基线为 glibc 2.39，依赖声明与两个 ELF 的符号需求相互校验。tar 安装器在系统写入前检查 ABI、工具和动态库。客户端在授权前检查工具及恢复定时器，并区分缺少工具、服务不可用与授权失败。Plasma 代理配置按 KDE_SESSION_VERSION 使用对应的 kreadconfig5/6；未声明版本时只因工具不存在而切换，执行失败保持 Unknown。
