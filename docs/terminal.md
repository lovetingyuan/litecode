# 集成终端

点击活动栏 Search 下方的 Terminal，或按 `Ctrl+反引号`，切换到终端。编辑器和终端切换时都保留状态，后台任务继续运行。

顶部 `+` 创建独立 tab，下拉菜单选择已安装的 PowerShell 7、Windows PowerShell、cmd 或 Git Bash。默认优先使用 PowerShell 7；没有打开项目时，从用户主目录启动，否则从项目根目录启动。

使用顶部的左右／上下分屏按钮拆分当前分区。新分区继承源分区的 Shell profile 和当前目录，包括 `cd` 后的目录。拖动分隔条调整尺寸，悬停到分区右上角即可关闭。tab 支持拖动排序、双击重命名和右键菜单。

点击终端分区外的工作区（例如标签栏空白处或状态栏）取消选中，再点击向右／向下分屏按钮，可在整个布局的右侧／下方创建新分区。新终端使用默认 Shell，并从当前项目根目录启动。

| 快捷键                   | 操作                       |
| ------------------------ | -------------------------- |
| `Ctrl+反引号`            | 切换终端与编辑器           |
| `Ctrl+Shift+反引号`      | 新建 tab                   |
| `Ctrl+Shift+5`           | 向右分屏                   |
| `Ctrl+PageUp / PageDown` | 上一个／下一个 tab         |
| `Alt+方向键`             | 切换分区                   |
| `Ctrl+Shift+W`           | 关闭当前分区               |
| `Ctrl+Shift+C / V`       | 复制选区／粘贴             |
| `Ctrl+C`                 | 有选区时复制，否则发送中断 |
| `Ctrl+F`                 | 查找终端输出               |
| `Ctrl+= / - / 0`         | 放大／缩小／重置字号       |

默认右键有选区时复制，否则粘贴；`Shift+右键` 打开终端菜单。`Ctrl+单击` 打开链接或本地文件位置。

从系统拖入文件或文件夹到终端分区，会按当前 Shell 的规则插入带引号的路径，不自动回车，也不切换工作区。受限模式阻止启动时，点击 `Trust Workspace and Retry`，确认信任后在原分区重试；取消则保留受限状态。

## 设置

终端工具栏的齿轮打开现有 JSONC 设置。`terminal.integrated.*` 设置带有说明与补全，也可以在 `.litecode/settings.json` 中覆盖。例如：

```jsonc
{
  "terminal.integrated.fontFamily": "Cascadia Mono, Consolas, monospace",
  "terminal.integrated.fontSize": 14,
  "terminal.integrated.lineHeight": 1.1,
  "terminal.integrated.cursorStyle": "bar",
  "terminal.integrated.scrollback": 5000,
  "terminal.integrated.defaultProfile.windows": "PowerShell",
  "terminal.integrated.profiles.windows": {
    "Clean PowerShell": {
      "source": "PowerShell",
      "args": ["-NoProfile"],
    },
    "Git Bash": null,
  },
  "terminal.integrated.env.windows": {
    "DEMO_PROJECT": "${workspaceFolder}",
  },
}
```

字体、光标、回滚与交互设置即时生效；启动目录、环境变量和 profile 只影响新会话。`fontFamily` 为空时继承编辑器字体。profile 支持 `path` 或 `source`、`args`、`env`；设为 `null` 隐藏对应项。目录和环境变量支持 `${workspaceFolder}`、`${userHome}`、`${env:NAME}`。

Shell 集成默认启用，只在新 Shell 进程中安装目录上报钩子，不修改用户 profile 文件。禁用集成或自定义启动命令覆盖集成后，分屏使用最后已知目录并显示提示。

关闭分区或标签页时，如果 Shell 还有子进程（包括后台子进程），会先提醒关闭将终止这些进程，默认选择取消；空闲 Shell 直接关闭。标签页内多个分区合并为一次确认，取消保留整个标签页。无法检查进程状态时也需要确认。此判断不包含 Shell 内置命令，例如 PowerShell 的 `Start-Sleep`。

确认关闭后结束对应 Shell 及子进程；关闭窗口、重载页面、撤销工作区信任或切换项目仍直接清理对应会话。正常退出移除分区；异常退出保留输出和退出码，可在原分区重新启动。终端会话、输出和布局不跨应用重启恢复。

## 验证

运行 `npm run dev`，另行完成 `cargo build --manifest-path src-tauri/Cargo.toml` 后，可执行：

```sh
node tools/verify-terminal-desktop.mjs
```

该脚本创建独立的便携测试目录，使用真实 Tauri/WebView2、PTY 和本机 Shell，验证导航、分屏、目录继承、设置、组合输入、退出清理、窗口隔离，以及 8 会话／4 可见分区持续输出 60 秒。结果、进程内存采样和诊断截图保存在 `tmp/verification/terminal-*`。命令往返时间包含自动输入整条命令、Shell 执行和检测输出的开销，不能视为单次按键延迟。

发布前完成 `npm run tauri -- build`，再执行 `node tools/verify-release.mjs`（可追加已安装的 `litecode.exe` 路径）。脚本在独立便携目录中运行发布程序，不需要开发服务器，检查六种语言的语法加载、CSP 错误，以及终端的输入、输出和工作目录。有 Microsoft Store PowerShell 别名时优先用它验证，防止开发环境的 PATH 掩盖安装后的启动问题。诊断截图与报告保存在 `tmp/verification/release-*`，高亮配色改为手动验收。

生产构建必须允许 Monaco 动态插入样式。`tauri.conf.json` 仅关闭 `style-src` 的自动 nonce 注入，以保留该指令已有的 `'unsafe-inline'`；脚本的 CSP 注入保持启用。Shell 启动时保留 Windows 应用执行别名原路径：这类文件可以由 `CreateProcessW` 执行，但 `canonicalize` 可能返回 Windows 错误 1920。
