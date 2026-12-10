# Fork decision record: 2026-12-10

Status: accepted
Fork: https://github.com/liumiaoqi/Arke (origin)
Upstream: https://github.com/Koimsurai/Arke (upstream)
Local checkout: `E:\Users\lmq\arke`
Forked from: upstream `main` at commit `588f3303` (upstream version 0.12.3)

## 背景

- 上游在 1.0 前不接受 pull request（见 CONTRIBUTING.md），但我们想要自己的构建和改动。
- 上游许可证是 AGPL-3.0-only：自用和内部修改没有分发义务；一旦分发构建物、
  或把修改版作为网络服务提供，就必须按 AGPL 提供对应源码。
- 需求是长期可升级：改动要能持续合并上游，而不是一次性重写。

## 决策

1. 远程布局：`origin` 指向个人 fork，`upstream` 指向 Koimsurai/Arke。
   升级 = `git fetch upstream` 后在 `main` 上 merge `upstream/main`。
   不用 rebase 改写已推送的历史。
2. 改动隔离：一个方向一组提交；优先新增 crate 或模块，少改上游共享文件；
   不做无关的格式化或重命名，降低冲突面。
3. 决策记录放 `docs/decisions/`，文件名 `yyyy-mm-dd-topic.md`。
   这是 fork 本地约定，不打算合回上游。
4. 构建环境：Windows + MSVC（本机为 VS 18 Insiders，用 `vcvars64.bat` 初始化）。
   `rust-toolchain.toml` 钉 1.100.0；在它装好之前，本地用 `RUSTUP_TOOLCHAIN=stable`
   （1.100.1）。
5. 不依赖上游接收补丁：上游开放 PR 之前，所有改动只服务本地；
   上游若日后接收，再逐条整理提交。
6. 候选方向（未承诺，按需立项）：下载器前端（mc-downloader）、内容搜索增强、
   高性能复制。每项单独写决策与验收，不混在同一个分支里。

## 构建与运行

```powershell
# 初始化 MSVC 环境后：
cargo build          # 产物在 target\debug\arke.exe
cargo arke           # 直接运行（.cargo/config.toml 的 alias）
cargo lint           # clippy -D warnings
cargo nextest run --workspace
```

临时包装脚本（不入库）：`%TEMP%\opencode\arke-build.cmd`，内容是
`vcvars64.bat` + `RUSTUP_TOOLCHAIN=stable` + `cargo build`。

## 合并流程

```powershell
git fetch upstream
git switch main
git merge upstream/main
cargo build
cargo nextest run --workspace
```

冲突在功能分支里解决，不在 `main` 上临时救火。
合并上游后先跑一遍测试再继续改。

## 风险

| 风险 | 说明 | 缓解 |
|---|---|---|
| GPUI 变动 | 依赖是每周快照 `gpui-pre` 加 `third_party/` 本地 patch，上游一更新就可能撞车 | 先合并、后改功能；patch 改动跟随上游节奏 |
| 长期漂移 | 单人 fork 容易攒着不合，越攒越难合 | 定期合并（至少每个上游稳定版一次） |
| AGPL 义务 | 分发构建物或提供网络服务时必须开源修改 | 保持仓库公开与许可证不变；分发前审查 |
| 上游不收补丁 | 我们的修复无法回流，只能自己维护 | 改动尽量小、可独立成提交，便于将来重放 |
| 与上游命名冲突 | 新增 crate/模块可能与上游将来同名 | 优先放在独立目录，命名带明确用途 |
