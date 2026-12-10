# Agent Note: Fork strategy from Koimsurai/Arke

Status: implemented

## Problem

- 上游在 1.0 前不接受 pull request（CONTRIBUTING.md），但我们既想要自己的构建，也要能改代码。
- 长期需求是能持续合并上游升级，而不是一次性重写。
- 上游许可证是 AGPL-3.0-only：自用和内部修改没有分发义务；一旦分发构建物、
  或把修改版作为网络服务提供，就必须按 AGPL 提供对应源码。
- 本机环境是 Windows + MSVC（VS 18 Insiders），`rust-toolchain.toml` 钉 1.100.0。

## Decision

Fork 建立于 2026-12-10，起点是上游 `main` 的 `588f3303`（上游版本 0.12.3）。
本地检出在 `E:\Users\lmq\arke`，fork 在 `https://github.com/liumiaoqi/Arke`。

1. 远程布局：`origin` 指向个人 fork，`upstream` 指向 Koimsurai/Arke。
2. 升级用 merge，不用 rebase：`git fetch upstream` 后在 `main` 上 merge `upstream/main`，
   不改写已推送的历史。
3. 改动隔离：一个方向一组提交；优先新增 crate 或模块，少改上游共享文件；
   不做无关的格式化或重命名，降低冲突面。
4. 决策记录放 `.agents/notes/{lifecycle}/{class}/yyyy-mm-dd-topic.md`
   （本文件是第一份）。这是 fork 本地约定，不打算合回上游。
5. 构建：`vcvars64.bat` 初始化 MSVC；`rust-toolchain.toml` 钉的 1.100.0 装好之前，
   本地用 `RUSTUP_TOOLCHAIN=stable`（1.100.1）。常用命令：`cargo build`、
   `cargo arke`、`cargo lint`、`cargo nextest run --workspace`。
6. 不依赖上游接收补丁：上游开放 PR 之前，改动只服务本地；将来若开放，再逐条整理。
7. 候选方向（未承诺，按需立项）：下载器前端（mc-downloader）、内容搜索增强、
   高性能复制。每项单独写 Agent Note 与验收，不混在同一个分支里。

## Alternatives considered

| 方案 | 为什么不选 |
|---|---|
| 只用上游发行版，外挂工具通过 Integration API 交互 | API 只读（state / open / run / commands / search），改不了 UI 和文件操作，下载面板这类做不进去 |
| Fork 但不再合并上游 | 上游迭代快（GPUI 快照、安全修复），很快失去可比性，也拿不到修复 |
| Fork 并用 rebase 跟踪上游 | 会改写已推送历史；冲突处理也不如 merge 可控 |
| 只提 issue，等上游实现 | 上游单人维护、PR 关闭到 1.0，周期不可控 |

## Consequences

- 维护成本：至少每个上游稳定版合并一次；冲突在功能分支解决，不在 `main` 上临时救火。
- 合并流程：`git fetch upstream` → `git switch main` → `git merge upstream/main` →
  `cargo build` → `cargo nextest run --workspace`。
- 风险：GPUI 是每周快照加 `third_party/` 本地 patch，上游一更新就可能撞车；
  单人 fork 容易攒着不合；AGPL 分发义务；上游不收补丁意味着修复只能自留。
- 边界：这是个人 fork，不向上游承诺质量或兼容；改动尽量小、可独立成提交，
  便于将来重放或上游接收。
- 构建环境的临时包装脚本（`%TEMP%\opencode\arke-build.cmd`）不入库。
