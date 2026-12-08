# 发行说明

反馈问题可以进 QQ 群：**1038624531**

## 下载

最新版本发布在 GitHub Releases：<https://github.com/YQXYK/AcctVault/releases>

提供两种形式：

- `AcctVault-<版本号>-setup.exe`：安装版，按当前用户安装到 `%LOCALAPPDATA%\Programs\AcctVault`，创建开始菜单快捷方式，可在“应用和功能”里卸载。
- `AcctVault-<版本号>-win64.zip`：便携版，解压后直接运行 `AcctVault.exe`。

两种形式共用同一份本地数据（`%LOCALAPPDATA%\AcctVault`、`%APPDATA%\AcctVault`），可以互相替换。

## 系统要求

- Windows 10 / 11（64 位）
- OCR 需要系统安装对应语言的识别包，中文识别需要简体中文语言包
- 同步到 GitHub 需要可访问 `api.github.com`，必要时在设置里配置 HTTP 代理

## 首次使用

1. 启动后设置主密码，并抄写只显示一次的恢复码
2. 导入、粘贴或拖放包含账户信息的图片进行识别
3. 核对结果后保存到本地保险库
4. 在「设置 → GitHub」绑定账号，自动创建私有仓库并同步密文

关闭窗口会留在托盘；从托盘「退出」结束进程后，下次启动需要重新解锁。

## 校验

每次发布都会在 Release 正文给出安装包 SHA-256，可用以下命令校验：

```powershell
Get-FileHash .\AcctVault-<版本号>-win64.zip -Algorithm SHA256
```

## 数据位置

- 保险库：`%LOCALAPPDATA%\AcctVault\vault.av`
- 设置：`%APPDATA%\AcctVault\settings.json`
- 日志：`%LOCALAPPDATA%\AcctVault\logs\acctvault.log`

卸载前请先备份 `vault.av` 与恢复码，删除后无法恢复。
