# WB-02 Release 资产一致性复核

时间：2026-12-16 18:21 GMT+8

GitHub API `GET /repos/bobby663698/bobbycat/releases/tags/v0.3.0`：
- tag `v0.3.0`，`draft=false`，`prerelease=false`，资产 7 个，全部 `state=uploaded`。
- 资产名：ZIP、`setup.exe`、`manifest.json`、`RELEASE-NOTES.md`、`RELEASE-NOTES.zh-CN.md`、`releases.json`、`SHA256SUMS.txt`。

本地目录 `E:/bc-release-v030-20261216` 逐一计算 SHA-256，与 API `digest` 对比：

| 资产 | 本地 SHA-256 前 16 位 | API digest 前 16 位 | 结果 |
|---|---|---|---|
| BobbyCat-0.3.0-Windows-x64.zip | 99a377d9f2911d6f | 99a377d9f2911d6f | OK |
| BobbyCat-0.3.0-windows-x86_64-setup.exe | c787fa853f278536 | c787fa853f278536 | OK |
| manifest.json | 931ef7af017a757b | 931ef7af017a757b | OK |
| RELEASE-NOTES.md | a9cd8b02291f78ed | a9cd8b02291f78ed | OK |
| RELEASE-NOTES.zh-CN.md | ae1b3715b5913278 | ae1b3715b5913278 | OK |
| releases.json | cf56672df3ef3252 | cf56672df3ef3252 | OK |
| SHA256SUMS.txt | 4117ce9c874b81a3 | 4117ce9c874b81a3 | OK |

`ALL_MATCH = True`。本地 `SHA256SUMS.txt` 里的两条大文件哈希与线上一致。

状态：PASS。
