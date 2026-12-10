# Changelog

## [0.1.1](https://github.com/allentong/tincan/compare/v0.1.0...v0.1.1) (2026-12-10)


### Bug Fixes

* **config:** unify extension config loading, home lookup, and field type errors ([#47](https://github.com/allentong/tincan/issues/47)) ([f87b2b9](https://github.com/allentong/tincan/commit/f87b2b912f316195186b68035d900b90cf38f785))
* **duration:** unify duration parsing and reject non-finite or negative env values ([#43](https://github.com/allentong/tincan/issues/43)) ([abb0e04](https://github.com/allentong/tincan/commit/abb0e04cdf8a3eb6243848c1806ff6f6390a03c0))
* **identity:** enforce SafeName across roles, harnesses, and wake drivers ([#44](https://github.com/allentong/tincan/issues/44)) ([9a88118](https://github.com/allentong/tincan/commit/9a881180068805b8a8bc2eea842ac94eeff8c0be))
* surface wake errors, keep waiting peers alive, tighten harness match ([#38](https://github.com/allentong/tincan/issues/38)) ([22833e6](https://github.com/allentong/tincan/commit/22833e6cc494d26083d2e0243170e4d50d47b0d4))
* **wait:** extract verified ReplyGatherer state machine and refresh heartbeat in Stop linger ([#46](https://github.com/allentong/tincan/issues/46)) ([4ecb387](https://github.com/allentong/tincan/commit/4ecb38799f01d3f595c0af6da71c556f24c6cee5))
* **wake:** make template fill single-pass, StderrLog collision-free, and centralize process-group spawn ([#49](https://github.com/allentong/tincan/issues/49)) ([351ba01](https://github.com/allentong/tincan/commit/351ba01e1c0c95c2684d22c1d71b51178c58b548))

## 0.1.0 (2026-10-09)


### Features

* add consult and delegate recipe skills ([223d5da](https://github.com/allentong/tincan/commit/223d5dacf52b7da05e47c8e97e2f0c46b40274ba))
* add consult and delegate recipes ([440ecb0](https://github.com/allentong/tincan/commit/440ecb09dfa83d940a55b7bb6937b535d4909d5e))
* hand off work to a started session (--stay, --new) ([#7](https://github.com/allentong/tincan/issues/7)) ([728ed02](https://github.com/allentong/tincan/commit/728ed02ab36965ba21f7f0816017da8b4fa8ed50))
* mail to a harness with no running session starts a quick one ([#6](https://github.com/allentong/tincan/issues/6)) ([2473aa1](https://github.com/allentong/tincan/commit/2473aa13e155be86db1e2cb712ef501b4e6bf0cf))
* plugin marketplace, Windows support, release binaries, Rust-only tests ([#1](https://github.com/allentong/tincan/issues/1)) ([83f7bda](https://github.com/allentong/tincan/commit/83f7bda7205252ba5d0d69abe657085dd26bfcb6))
* self-update with a daily check, and release-please releases ([#25](https://github.com/allentong/tincan/issues/25)) ([6c0bd89](https://github.com/allentong/tincan/commit/6c0bd8987fa1c106c9cfd16a90a5b160de6c7b5d))
* tincan, a local message bus between agent sessions ([58f6ace](https://github.com/allentong/tincan/commit/58f6ace244585c2d505b09ed29552cf1eaa220c9))
* zero-setup tincan (auto team, auto registration, bundled skill, UUID ids) ([#4](https://github.com/allentong/tincan/issues/4)) ([5ac878f](https://github.com/allentong/tincan/commit/5ac878f340a46a90ffb7389673fd476229042bc7))


### Bug Fixes

* make peek pagination resumable ([e4e1bcb](https://github.com/allentong/tincan/commit/e4e1bcbe82cad75e159335500b8d70da5690b3d1))
* onboarding, no API-billed live runs, review fixes ([#3](https://github.com/allentong/tincan/issues/3)) ([b81d324](https://github.com/allentong/tincan/commit/b81d3249fc280f6ada3d9ed571fe04747a4821c1))
* only agent sessions auto-register, not shells under the harness app ([#5](https://github.com/allentong/tincan/issues/5)) ([268f4a5](https://github.com/allentong/tincan/commit/268f4a5954d1c47f82dec3376080153fd0512333))
* preserve final replies during peer exit ([ebf7585](https://github.com/allentong/tincan/commit/ebf758567a8bdddfbcd4f65ce1039f0d5c375ee5))
* **security:** launched Claude gets an allow-list; fix wait --replies-to race ([#8](https://github.com/allentong/tincan/issues/8)) ([39cf04f](https://github.com/allentong/tincan/commit/39cf04f8b1ef2d3738affcfd6bd42093e28cdf12))
* wake idle auto-registered sessions ([aee6ee8](https://github.com/allentong/tincan/commit/aee6ee8b9b75aeedd11f90b18e9635dbe3ac34fd))
* wake idle auto-registered sessions ([172b2a3](https://github.com/allentong/tincan/commit/172b2a37aa5ad96a8325330384cfdace98ab36ab))
