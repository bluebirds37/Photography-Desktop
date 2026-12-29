# 7. 设置与 FFmpeg 组件

[English](../en/07-settings-ffmpeg.md) · [文档首页](README.md)

## 7.1 全局设置

点击顶部齿轮打开设置。智能体 API 页可配置服务地址、模型和密钥并测试连接。快捷键页支持按名称、分类或按键搜索。点击按键录入新组合，保存后立即生效。按 Ctrl + / 可直接打开总览。

## 7.2 视频组件

查看当前版本、来源、可执行文件和已安装版本。Windows 提供下载和压缩包安装。安装进度显示在设置页和状态栏。

## 7.3 组件目录

### 位置

```text
<可执行文件目录>/components/ffmpeg/
```

如果程序目录不可写（例如安装在只读位置），回退到：

| 平台 | 回退路径 |
|------|----------|
| Windows | `%LOCALAPPDATA%\TimelapseAssistant\components` |
| macOS / Linux | `%LOCALAPPDATA%` 未设置时使用系统临时目录：`<临时目录>/TimelapseAssistant/components` |

### 结构

```text
components/
  ffmpeg/
    versions.json
    <version>/
      ffmpeg(.exe)
      ffprobe(.exe)
      *.dll            # Windows 构建附带
```

`versions.json` 记录：

- 当前选中的版本（或 `system`）；
- 所有已安装版本的目录名、来源、安装时间；
- 是否已完成首次自动安装。

### 查找顺序

1. `versions.json` 中选中的内置版本；
2. 环境变量 `TIMELAPSE_FFMPEG` 指向的可执行文件；
3. 系统 `PATH` 中的 `ffmpeg`；
3. macOS 常见路径：`/opt/homebrew/bin/ffmpeg`、`/usr/local/bin/ffmpeg`、`/usr/bin/ffmpeg`；
4. Windows 常见安装目录（由系统查找逻辑覆盖）。

找到第一个可用文件即停止。

## 7.4 平台差异

Windows 缺少 FFmpeg 时会在启动时尝试镜像和官方源。安装失败后下次启动会重试。macOS 和 Linux 使用系统版本。

## 7.5 操作说明

### 下载最新版

从官方源下载 Windows essentials 构建，解压后安装到组件目录。需要网络连接；下载失败会保留当前版本并在卡片中提示错误。

### 从压缩包安装

选择一个 ZIP 或 TGZ：

1. 解压到临时目录；
2. 递归查找 `ffmpeg` / `ffmpeg.exe`；
3. 复制可执行文件与同目录运行库到 `components/ffmpeg/<version>/`；
4. 解析版本并写入清单。

适合离线机器或自定义构建。

### 切换版本

版本列表中每个内置版本都可点击「使用」。切换只修改 `versions.json` 的当前选择，不移动文件。切换后新的渲染会使用新版本；正在运行的渲染不受影响。

### 卸载版本

点击版本旁的「卸载」删除对应目录并从清单移除。卸载当前版本后会自动选择其他可用版本。

## 7.6 命令行等价操作

所有设置操作都可以在终端完成：

```bash
tlcore ffmpeg-status          # 当前来源、版本、路径、组件目录、已安装版本
tlcore ffmpeg-import          # 导入系统 FFmpeg
tlcore ffmpeg-install         # 从镜像安装
tlcore ffmpeg-install-latest  # 从官方源安装最新版
tlcore ffmpeg-use <version>   # 切换到内置版本
tlcore ffmpeg-system          # 回退系统 FFmpeg
tlcore ffmpeg-uninstall <v>   # 卸载内置版本
```

`ffmpeg-status` 输出示例：

```text
当前来源: managed
当前版本: 7.1
可执行文件: /Applications/Timelapse Assistant.app/Contents/MacOS/components/ffmpeg/7.1/ffmpeg
组件目录: /Applications/Timelapse Assistant.app/Contents/MacOS/components
已安装内置版本: 1
  7.1 (official · 2026-10-29T15:02:11+08:00)
```

详见 [命令行与文件格式](08-cli-and-files.md)。

## 7.7 故障与恢复

| 现象 | 可能原因 | 处理 |
|------|----------|------|
| 状态一直「需要 FFmpeg」 | 系统无 FFmpeg，自动安装失败 | 安装系统 FFmpeg 后重启，或从压缩包安装 |
| 安装卡在下载 | 网络不可达或镜像超时 | 稍后重试，或改用「从压缩包安装」 |
| 切换版本后仍显示旧版本 | 渲染进程仍在使用旧文件 | 重启程序；确认 `versions.json` 的当前选择 |
| 卸载失败 | 该版本正在使用 | 先切换到其他版本 |
| macOS 提示无法打开 | 未签名构建被 Gatekeeper 拦截 | 在「隐私与安全性」允许，或本地重新构建 |
| 组件目录不可写 | 程序安装在只读位置 | 程序会自动回退到用户数据目录；也可移动程序到可写位置 |

> 删除 `versions.json` 会让程序忘记当前选择，但不会删除已安装目录；下次启动会重新探测并可能重新写入清单。

---

[← 上一篇：渲染与输出](06-rendering.md) · [下一篇：命令行与文件格式 →](08-cli-and-files.md)
