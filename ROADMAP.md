# 产品路线图

> 原则：每项有明确的启动触发条件，不提前背复杂度。优先级按 难度 × 价值 排列。
> 版本节奏：patch = 修复/素材，minor = 新功能，1.0.0 = 认为稳定。发版 = `npm run bump -- x.y.z` → commit → tag → CI 自动打包进 draft release。

## 已完成（M1 核心闭环）

- 项目注册 / robocopy /MIR 同步（目录与单文件条目）
- 备份目录 → 远端 git 批量备份（历史冲突检测与修复：force_push / restore_from_remote）
- 恢复（以远端为准）/ 跨设备项目关联（手动恢复 + 关联向导）
- 托盘常驻 + 定时同步、亮暗主题、同步清单目录勾选、备份目录整体迁移
- GitHub Actions 自动打包（Windows x64，tag 触发 → draft release）
- v0.1.1：首个经 CI 自动构建的版本

## P1 · M4 应用内自动更新（Windows x64）

**难度低 / 价值高**。对齐 skills-manager 的 updater 能力。

- [ ] `npm run tauri signer generate` 生成签名密钥对；私钥进 Actions Secrets（TAURI_SIGNING_PRIVATE_KEY / _PASSWORD）
- [ ] `tauri.conf.json`：`createUpdaterArtifacts: true` + `plugins.updater` 公钥与 endpoint（`releases/latest/download/latest.json`）
- [ ] 重新引入 `tauri-plugin-updater`（Cargo + lib.rs 注册 + capabilities 权限）
- [ ] `release.yml`：tauri-action 加签名密钥环境变量，自动产出签名更新包 + latest.json
- [ ] 前端：设置页"检查更新"按钮 + 启动静默检查（发现新版 → 确认框 → 下载验签安装 → 重启）

## P2 · M5 macOS (arm64) 支持

**难度中高 / 价值中**。启动条件：实际出现 Mac 使用场景。

- [ ] 同步引擎平台抽象：Windows robocopy / macOS-Linux rsync 双实现（含删除统计口径对齐）
- [ ] 路径、托盘、打开目录等 `cfg(windows)` 分支的平台适配
- [ ] CI 加 macos-latest leg（先不做签名公证，自用无碍）
- [ ] 真机验证一轮同步/备份/恢复

## P3 · M6 Windows arm64 支持

**难度低 / 价值低中**。启动条件：拿到 ARM Windows 设备。

- [ ] CI 矩阵加 `aarch64-pc-windows-msvc` leg
- [ ] 真机验证

## P4 · M7 Linux (x64) 支持

**难度中高 / 价值低**。启动条件：有真实 Linux 桌面需求。

- [ ] rsync 同步路径（与 M5 共用平台抽象）
- [ ] 打包格式（deb / AppImage）+ 托盘依赖（libappindicator）
- [ ] 主流发行版验证

## 既有规划

- **M2 CLI**：`docs-backup-manager`（别名 `dbm`）命令行 + 确认门——对齐 skills-manager 的 CLI 能力（它每个平台附带 CLI 二进制）。
- **可选 · macOS 公证签名**：需 Apple 开发者账号（$99/年），仅当应用公开分发给他人时做；自用不需要。

## 明确不做

- iOS / Android：本地目录备份的场景在移动沙箱上不存在。
- Windows x86（32 位）：夕阳平台，负收益。
