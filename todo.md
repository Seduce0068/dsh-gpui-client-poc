---
type: Todo
title: "dsh-gpui-client-poc プロジェクトTODO"
description: "dsh-gpui-client-poc 固有のタスク。横断タスクはグローバルTODOへ。"
tags:
  - todo
  - tasks
  - "dsh-gpui-client-poc"
generated:
  by: opencode
  at: "2026-11-17T20:11:47+09:00"
status: current
verified:
  by: "dsh-agent (lead)"
  at: "2026-11-28T18:03:00+09:00"
---

## 進行中

（なし）

## 未着手

### 優先度: 高（swarm-unlimited 2026-11-28 23:24 R6 で追加）

### 優先度: 中（swarm-unlimited 2026-11-28 23:24 R6 で追加）

- [ ] `fixture-unapplied-config-warnings` — `fixtures/text-turn.cordis.yml` の
  `reasoningEffort` / `compression` が host 側で未適用のため、UI と stderr に
  「未適用」警告を表示し回帰テスト追加。本実装の要否は判断事項として残す。
  根拠 `src/bin/cordis_composition_ui.rs:154-172,210-214,434-443` / DISC-OPS / confirmed。
- [ ] `flaky-test-timing` — 固定 sleep 依存を低減: `acp_probe.rs:380` の
  10ms×100 ポーリング、`acp_stream_ui.rs:901` の 20ms、`acp_stream_ui.rs:1307` の
  50ms cancel を決定論的待機／即時 cancel へ、`acp_probe.rs:438,519` の
  `sleep 30` を短縮＋grace 延長。根拠 DISC-TEST / confirmed/likely。
- [ ] `okf-frontmatter-for-rounds` — `investigation/README.md` と
  `investigation/round-1.md` 〜 `round-5.md` に OKF の `type` のみ付与
  （H1 を残すため title は入れない）。本文履歴は不変、markdownlint 確認。
  根拠 DISC-DOCS / confirmed（親判断: 予約ファイルは index.md/log.md のみ）。
- [ ] `todo-memo-js-evaluated` — `todo.md:438` の `!!js` 判断待ちを
  「現行 pin の host loader で評価済み」へ更新し、静的値化は仕様変更時のみ
  判断事项へ残す。根拠 `src/bin/cordis_composition_ui.rs:399-403,689-755`,
  `src/bin/cordis_entries_toggle_ui.rs:939-1013` / DISC-OPS / confirmed。

### 優先度: 低（swarm-unlimited 2026-11-28 23:24 R6 で追加）

- [ ] `emit-direct-println-cleanup` — `acp_stream_probe.rs:77,177-178` の
  `println!` と `acp_prompt_probe.rs:66,74` の `eprintln!` を共有 `emit` 経由へ。
  本番宛先は不変で、OUTPUT_CAPTURE による検証性を統一。
  根拠 DISC-CODE / confirmed（前回は観測差なしで却下したが、回帰テスト固定を
  目的とする範囲で採用）。
- [ ] `failure-classification-boundary-test` — `AcpFailureKind::classify` の
  複合メッセージ（balance + 401 等）の優先順位境界テストを追加。
  根拠 `src/bin/acp_llm_probe.rs:76` / DISC-TEST / confirmed。
- [ ] `bridge-service-not-found-test` — `visible_commands` の
  `ServiceNotFound` 分岐テストを追加。根拠 `src/bin/cordis_bridge.rs:85` /
  DISC-TEST / confirmed。
- [ ] `shared-test-dedup-review` — 共有モジュールの純粋テストが 6 bin で
  重複実行される設計を維持するか、1 箇所へ集約するかを検討し、
  変更する場合は実 subprocess テストを bin 側 1 回に維持。
  根拠 `src/acp_launch.rs:521`, DISC-TEST / confirmed（前回判断との整合確認）。

### 優先度: 高（swarm-unlimited 2026-11-28 最終バックログ補充で追加）

### 優先度: 中（swarm-unlimited 2026-11-28 最終バックログ補充で追加）

### 優先度: 低（swarm-unlimited 2026-11-28 最終バックログ補充で追加）

### 優先度: 高（swarm-unlimited 2026-11-28 review+discovery で追加）

### 優先度: 中（swarm-unlimited 2026-11-28 review+discovery で追加）

- 2026-11-28 最終バックログ補充イテレーション検証: redact 別トークン値消費
  （Bearer 値の回帰は R4 指摘を反映し境界テスト追加）、5 probe の main Err redact、
  stream_ui の status redact（offline duplex 回帰テスト追加）、版数・件数・説明の
  ドキュメント整合を実施。`cargo fmt --all -- --check` / `cargo check --bins` /
  `cargo clippy --bins --all-targets -- -D warnings` / `cargo test --bins`
  （286 passed, 0 failed）すべて exit 0。Betterleaks git/dir hit zero。
  markdownlint は `cross-review/README.md:44` の HEAD 既存行で失敗（今回差分なし）
  のため baseline として区別。R4 の 20ms sleep フレーク指摘は likely のため却下。
- 2026-11-28 仕上げイテレーション検証: 共有モジュールの実 subprocess テストを
  `acp_probe.rs` へ移動（6重→1回）、WaitFailed 表示契約・空 HOME / 空 DSH_BIN
  境界をテスト追加、`Cargo.toml` に `rust-version = "1.88.0"`（rustc 1.88.0 と一致）、
  smoke スクリプトに証跡 PNG の削除・stop_app の timeout/KILL・事前確認・
  STOP_WAIT_SEC 整数検証を追加。`bash -n` exit 0、
  `STOP_WAIT_SEC=0.5` で明示 FAIL exit 1 を実証。fmt / check / clippy -D warnings /
  `cargo test --bins`（284 passed, 0 failed）すべて exit 0、Betterleaks git/dir hit zero。

### 優先度: 低（swarm-unlimited 2026-11-28 review+discovery で追加）

### 優先度: 高（swarm コンボ 2026-11-23 round 283 で追加）

### 優先度: 中（swarm コンボ 2026-11-23 round 283 で追加）

### 優先度: 低（swarm コンボ 2026-11-23 round 283 で追加）

### 優先度: 高

### DSH 調査 ラウンド4-5 による訂正（2026-11-17、既存行は削除せず参考として残す）

### 優先度: 中

### 優先度: 低

## 完了

完了済み項目（トップレベル `- [x]`）は [docs/todo-archive.md](docs/todo-archive.md) に退避しています。

## メモ

- グローバルTODO: 複数プロジェクト横断のタスクは各環境の管理場所（または別リポジトリのトラッカー）で管理する。
- 本一覧は `cross-review/cycle-001/final.md` の G1〜G8 から生成。詳細な根拠・却下仮説・未確認項目は同ファイルを参照。
- レビューは修正を伴わない。ソースコードは未変更（`git status` は `cross-review/` と `investigation/` のみ未追跡）。
- 却下済み: fixture 7エントリ説、README バイナリ表不一致、`sk-demo` の env 汚染、引数インジェクション、MIT=AGPL 違反 ほか final.md に11件記載。
- 次サイクルでは「未確認」項目（ACP 外部リサーチ、IME 状態 API、GUI 実列挙、性能実測、NOTICE 同梱）を優先する。
- 2026-11-17T21:20+09:00: DSH セッションの `investigation/round-4.md`（反証）と `round-5.md`（実実行・自己監査）の結果を、**既存行を保持したまま** 「DSH 調査 ラウンド4-5 による訂正」セクション等へ追記。`investigation/final.md` に全統合結果あり。
- DSH r5 自己監査 AUDIT-05: `ux-pool-triage` は未実施。UX43件のうち主要7件のみ登録済みで、B-29 deep-link / B-31 background-startup / B-5 session-folders は完全消滅。B-9 仮想化・B-26 トレイは結論のみでタスク化されていない。triage 時に「却下/後回し」を明示記録すること。
- DSH r5 検出の新規 P0: `fs-read-errors-abort-before-window`（存在しないパスで Window が開かずエラー非表示、再現容易）、`state-json-corruption-and-silent-save-failure`（破損 JSON で選択が初期化、保存失敗が黙って捨てられ再起動で revert）、`detached-poll-keeps-strong-entity-alive`（strong Entity + detached task + 終了条件なし、`investigation/round-5.md` E-1/E5B-08）。
- 要相談（エージェント判断しない事項）: 案C継続 vs 案B（gpui-pre + gpui-component）移行、モデル残高補填 or モック検証、`dsh` 本体の ACP 対応方針、配布時 Apache-2.0 NOTICE、gpui 0.3 再判断タイミング。詳細は `investigation/final.md`「ユーザーへの意思決定事項」。
- 2026-11-28 swarm-unlimited R6（review+discovery 32 エージェント、失敗0）で判断待ちとしてメモ化した候補（TODO 化せず）: `agent-client-protocol` 5.3.0 / `tokio` 1.54.1 更新可否（README の xattr 衝突リスクと `cargo audit` 再評価を伴う）、`fixtures/text-turn.cordis.yml` の `!!js` 式は現行 pin の cordis-rs / UI が host 側で評価済み（`src/bin/cordis_composition_ui.rs:399-403,689-755`、`src/bin/cordis_entries_toggle_ui.rs:939-1013`）。静的値化は仕様変更が必要な場合のみ判断する、DSH 実 `protocolVersion` と approval/request の実 JSON-RPC キャプチャ、背圧／リングバッファ導入とバースト観測、グラフェーム単位 Backspace の Wayland 実機実験、不正 UTF-8 CLI 引数（`args_os` 化）、window `app_id` 明示設定、dsh ハング時の bounded wait、`scripts/smoke-gui.sh` 実実行と証跡取得、Fiber `strong_count` / `register_fiber` 登録残り、`investigation/ux-pool-triage.md` の次フェーズ候補（B-31 / B-39 / B-41 等）。いずれも実実行・仕様変更・優先度判断を伴うためユーザー承認待ち。
- 2026-11-28 のローカル確認: `betterleaks git` は hit zero（exit 0）。ただしリポジトリに `.pre-commit-config.yaml` は存在せず、CI は `audit: false`（`.github/workflows/ci.yml:26`）。pre-commit 主軸のシークレットゲート追加は設定変更を伴うためユーザー承認待ち。（2026-12-16 追記: CI は現行 `audit: true` へ移行済み。本行は当時の記録として保持。）
- 2026-11-28 23:24 R6 裁定: モデル出力本文（`acp body:` / `chunk:`）の redact は
  「結果は逐語 stdout」契約と矛盾するため却下（DISC-CODE の当該指摘は不採用）。
  `SECRET_KEYS` の別名拡充（`client_secret` 等）は秘密ポリシー判断のためメモ止め。
  `Seduce0068` は公開リポジトリのオーナー識別子でサニタイズ対象外、
  `passkey-gateway/docs/...` 参照は known:yes で受容済み、上流 crate の公開
  連絡先メールと `/home/operator` 等のテスト用プレースホルダも変更不要。
  CI ツールチェーンは MSRV 1.88.0 のみを標準ゲートとする（stable 併用は別途判断）。
  fixture の reasoningEffort / compression は本実装を今は行わず警告表示のみ。
  in-flight キャンセルテストは pending connect 限定を維持、実 dsh / GUI smoke の
  実行は手動確認として残す。共有テストの 6 重は純粋関数のみで無害、
  実 subprocess は bin 側 1 回という前回判断を維持。
- 2026-11-28 23:55 検証: CI input は委譲先 v1 定義と一致（rust_toolchain / extra_gates）、
  YAML parse 成功、smoke の不正入力 4 ケースが FAIL exit 1、
  残存ローカルパス/PID なし、Betterleaks git/dir hit zero、
  fmt / check / clippy -D warnings / `cargo test --bins`（296 passed, 0 failed）。
  R4 低優先指摘「実行ビットではなく X_OK 相当で判定すべき」は却下:
  完全な判定には libc FFI（unsafe 禁止）または新規依存が必要で、
  現在の mode 0o111 チェックは is_file のみより保守的かつ実 dsh は owner 実行可能。
  厳格な X_OK 判定は設計判断として残す。
