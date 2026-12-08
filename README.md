# 账户密匣 AcctVault

Windows 桌面账号保险库。导入或粘贴图片，识别账户信息，人工确认后加密保存在本机，并把密文同步到 GitHub 私有仓库。

- 反馈问题可以进这个 QQ 群：**1038624531**

下载：最新发行版见 <https://github.com/YQXYK/AcctVault/releases>，
推荐使用 `AcctVault-<版本号>-setup.exe` 安装；也可以下载 `AcctVault-<版本号>-win64.zip` 解压即用。详见 `RELEASE.md`。

## 功能

- 全局快捷键唤出窗口，托盘常驻，开机自启动不弹解锁框
- 白天与黑夜主题（白/黑配色），默认白天，可在侧栏或设置中切换
- 本地运行日志，2 MB 轮转保留 3 份，设置页可打开日志目录
- 导入、粘贴或拖放图片，Windows 原生 OCR 识别，按版面还原多行与“标签 + 值”布局
- 识别结果先进入确认表单，平台、网址、账号、密码、备注、标签、自定义词条均可修改
- 本地加密保险库，支持搜索（含标签）、编辑、删除、复制、导出 Markdown（需输入 `EXPORT` 确认）
- 复制密码后 30 秒自动清除剪贴板，且不写入 Win+V 历史或云剪贴板
- 无操作自动锁定（默认 10 分钟，可在设置中调整），锁定时清零密钥并清除自己写入的剪贴板内容
- 支持导出加密备份（`.av` 副本）
- 列表行内直接预览标签与备注摘要，右侧详情面板展示完整信息
- GitHub 私有仓库密文同步，按条目做三方合并，冲突时保留副本，绑定即自动创建私有仓库并写入说明文档，支持代理
- 多设备登记与撤销
- 支持在设置中直接修改主密码，无需轮换数据密钥
- 支持单独重新生成恢复码，旧恢复码立即失效，其他已登记设备不受影响
- 自动检查 GitHub 最新发行版（每天最多一次，可在设置中关闭），发现新版本时给出下载链接
- 应用图标与界面 logo 统一使用项目 `assets/` 内图标

## 加密模型

- 数据密钥 `DEK` 为随机 256 位，保险库正文使用 XChaCha20 流加密与 Poly1305 认证（AEAD）。
- `DEK` 用 Shamir 2-of-3 拆成机器份额、密码份额、恢复码份额。
- 密码份额和恢复码份额分别用 Argon2（id 模式，128 MiB、t=3、p=1）派生的密钥包裹。
- 机器份额优先用 TPM 2.0 中的不可导出 RSA 密钥封装（Microsoft Platform Crypto Provider）；TPM 不可用时回退到 Windows DPAPI。
- 本机解锁：机器份额 + 密码，或机器份额 + 恢复码。
- 陌生机器解锁：密码 + 恢复码，成功后自动登记本机。
- 恢复码只在创建时显示一次，程序不保存明文。
- 密钥只存在内存中，进程退出即清零。

### 安全边界

- 机器份额优先由 TPM 直接封装，不再依赖 DPAPI 主密钥是否由 TPM 保护。TPM 密钥不可导出，但当前没有启用 `NCRYPT_UI_PROTECT`，同机同用户的进程仍可调用该密钥；需要用户在场时应再配合 Windows Hello。
- 清空 TPM、重装系统或更换主板后，机器份额无法恢复，需要密码 + 恢复码重新登记。
- 重新生成恢复码不会轮换数据密钥；已复制走的旧文件仍可用旧恢复码解密，要彻底作废旧份额需要撤销设备或重建保险库。
- 撤销其他设备会轮换 `DEK` 并全量重加密，撤销后旧设备无法解密新版本，但它已经复制走的旧文件仍然可解。
- 保险库头部会暴露设备数量、创建时间等元数据，正文和条目内容不可见。
- 头部带单调递增的 `epoch`，本机用 DPAPI 记录已见版本；远端文件被回滚到旧版本时会拒绝打开。首次在新机器上打开不受此保护。
- 忘记密码且丢失恢复码，数据无法恢复。
- 导出的 Markdown 是明文，包含密码，默认需要二次确认。
- 数据密钥存放在 `VirtualLock` 锁定、并从 Windows 错误报告转储中排除的内存页，退出时清零。管理员权限下的完整内存转储仍可能绕过这层防护。

## 使用

1. 首次启动设置主密码，抄写恢复码。
2. 点“图片识别”或“导入图片”，选择一张包含账户信息的图片；也可以直接按 Ctrl+V 粘贴，或把图片拖进窗口。
3. 核对识别结果并保存。
4. 在设置 → GitHub 中点“绑定 GitHub（浏览器授权）”，已安装 `gh` 时自动打开浏览器授权；也可以手动填写访问令牌。
   绑定成功后程序自动创建私有仓库 `acctvault-vault` 并写入说明文档，请勿删除该仓库。
5. 勾选“保存后自动同步”，或点“立即同步”。

关闭窗口会留在托盘。无操作超过设定时间会自动锁定；托盘菜单“退出”会结束进程，下次启动必须重新解锁。

## 数据位置

- 保险库：`%LOCALAPPDATA%\AcctVault\vault.av`
- 上一版备份：`%LOCALAPPDATA%\AcctVault\vault.av.bak`
- 同步基准：`%LOCALAPPDATA%\AcctVault\vault.base`（用数据密钥加密）
- 本机版本记录：`%LOCALAPPDATA%\AcctVault\vault.state`（DPAPI 封装）
- 设置：`%APPDATA%\AcctVault\settings.json`
- 日志：`%LOCALAPPDATA%\AcctVault\logs\acctvault.log`
- 开发目录：设置环境变量 `ACCTVAULT_HOME`，保险库和设置都会放到该目录

GitHub 令牌用 DPAPI 加密后写入设置文件，不进入仓库。

## 更新检查

- 每次启动后在后台请求 GitHub Releases，失败不影响使用，也不会阻塞界面。
- 先走 API，被限流时自动改用 `releases.atom`；配置的代理不可用时再直连重试一次。
- 结果和检查时间写入 `settings.json`，每天最多检查一次。
- 只提示版本和下载地址，不自动下载或替换程序；下载后请自行用 `Get-FileHash` 校验 SHA-256。

## 主题色

- 白天模式：白色/浅灰背景，黑色文字与按钮，强调色 `#111111`
- 黑夜模式：近黑背景，浅色文字与按钮，强调色 `#F5F5F5`
- 状态色单独定义：成功绿、警告琥珀、错误红，浅色模式使用更深色值保证对比度

## 构建

项目自带 GNU 目标工具链和 MinGW，执行：

```powershell
.\build.ps1
```

产物位于 `..\target\x86_64-pc-windows-gnu\release\acctvault.exe`。
已生成的发行版位于 `dist\AcctVault.exe`。

一键出包（编译 + 拷贝 + 打 zip + 生成安装包 + 计算 SHA-256）：

```powershell
.\release.ps1
```

产物为 `dist\AcctVault.exe`、`dist\AcctVault-<版本号>-win64.zip` 与 `dist\AcctVault-<版本号>-setup.exe`。

安装包由 Inno Setup 编译。脚本会依次查找 `ISCC.exe`：PATH、`..\.local-tools\InnoSetup6`、`%LOCALAPPDATA%\Programs\Inno Setup 6`、`Program Files`。找不到时只产出便携 zip，不报错。安装包按用户安装到 `%LOCALAPPDATA%\Programs\AcctVault`，不需要管理员权限。

手动构建：

```powershell
$env:RUSTUP_HOME="..\.toolchain\rustup"
$env:CARGO_HOME="..\.cargo-home"
$env:PATH="..\.toolchain\mingw\w64devkit\bin;..\.toolchain\cargo\bin;$env:PATH"
$env:CC="gcc"
$env:AR="ar"
$env:DLLTOOL="dlltool"
$env:CARGO_TARGET_DIR="..\target"
cargo build --release
```

## 测试

```powershell
cargo test --lib
```

覆盖 Shamir 任意两份额恢复、AEAD 篡改检测、Argon2 派生、保险库创建/解锁/恢复码/篡改拒绝、字段提取和 Markdown 渲染。

## 已知限制

- 仅支持 Windows。
- OCR 依赖系统已安装的识别语言包，支持 PNG、JPG、JPEG、BMP。
- 两台设备同时编辑同一条目时按更新时间取较新版本，另一版本保留为“冲突副本”。
- 修改主密码不会轮换数据密钥；其他设备下次同步会自动采用新的密码份额，需要用新密码重新解锁。
