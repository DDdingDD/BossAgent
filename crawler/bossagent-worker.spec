# -*- coding: utf-8 -*-
"""BossAgent Python sidecar 的 PyInstaller 打包说明（M6 阶段 C，ADR-023；one-dir）。

由 desktop/scripts/build-sidecar.mjs 调用：
    python -m PyInstaller --noconfirm --clean --distpath crawler/dist --workpath crawler/build crawler/bossagent-worker.spec
产物 crawler/dist/worker/（worker.exe + _internal/），electron-builder 的 extraResources 把它整个放进
<资源目录>/resources/crawler/——Rust 的 WorkerTarget::locate 先找 worker.exe，找不到再回退 worker.py。

- 入口是 worker.py（模块名 worker）；``protocol`` 与入口同目录，``boss_crawler`` 在函数体内延迟导入，按 hiddenimports 带入。
- ``golden/`` 以数据文件带入：打包版 worker._golden() 从 ``sys._MEIPASS`` 取（one-dir 下即 ``_internal/``）。
- DrissionPage 自带 ``_configs/configs.ini``，tldextract 自带后缀列表快照——都用 collect_* 带上；其余依赖（lxml / requests / psutil 等）由 PyInstaller 自带 hook 处理。
- ``console=True``：后端以 CREATE_NO_WINDOW 拉起，不出窗口；协议事件逐行 flush 到 stdout 管道，不依赖 ``PYTHONUNBUFFERED``（冻结后的解释器忽略 PYTHON* 环境变量）。

本文件只描述打包，不改动 sidecar 的行为；``worker.exe --self-test`` 与 ``--import-check`` 由构建脚本在打包后各跑一次。
"""

import os

from PyInstaller.utils.hooks import collect_all, collect_data_files

root = os.path.abspath(SPECPATH)  # noqa: F821 - PyInstaller 执行 spec 时注入

datas = [(os.path.join(root, "golden"), "golden")]
binaries = []
hiddenimports = ["boss_crawler"]

# DrissionPage 自带 _configs/configs.ini
datas += collect_data_files("DrissionPage")

# tldextract 在导入时读取随包的后缀列表快照（没有缓存时会尝试联网）；整包收集以免漏掉它的数据与动态子模块
tld_data, tld_binaries, tld_hidden = collect_all("tldextract")
datas += tld_data
binaries += tld_binaries
hiddenimports += tld_hidden

analysis = Analysis(
    [os.path.join(root, "worker.py")],
    pathex=[root],
    binaries=binaries,
    datas=datas,
    hiddenimports=hiddenimports,
    hookspath=[],
    hooksconfig={},
    runtime_hooks=[],
    excludes=["tkinter", "unittest"],
    noarchive=False,
    optimize=1,
)
pyz = PYZ(analysis.pure)  # noqa: F821

# worker.exe 不出窗口，但资源管理器 / 任务管理器里看得到：仓库里有生成的应用图标（desktop/scripts/make-icon.mjs）就用它
icon = os.path.normpath(os.path.join(root, "..", "desktop", "build", "icon.ico"))
if not os.path.isfile(icon):
    icon = None

exe = EXE(  # noqa: F821
    pyz,
    analysis.scripts,
    [],
    exclude_binaries=True,
    name="worker",
    debug=False,
    bootloader_ignore_signals=False,
    strip=False,
    upx=False,
    console=True,
    disable_windowed_traceback=False,
    argv_emulation=False,
    icon=icon,
    target_arch=None,
    codesign_identity=None,
    entitlements_file=None,
)

coll = COLLECT(  # noqa: F821
    exe,
    analysis.binaries,
    analysis.datas,
    strip=False,
    upx=False,
    upx_exclude=[],
    name="worker",
)
