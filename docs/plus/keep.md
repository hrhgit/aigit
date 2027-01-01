# aigit-keep

按[简化方案](../plan-native/files-history.md)在本机为目录单独保存历史。每台机器分别声明。

`aigit keep add /notes/` 先安装忽略规则，核对成功后启用。用 `aigit keep save` 手动保存，`aigit keep log /notes/` 查看历史。默认不同步。

## 只在本机保存

默认安装包含 `aigit-keep`。已有仓库可运行 `aigit setup --only keep` 选择这个插件，或按原配置重跑 `aigit setup`。需要轮末保存时还要接入支持轮末通知的 `aigit-agent` 和宿主。

1. 在要保存的工作目录运行 `aigit keep add /notes/`。先声明再写文件。已有文件先停写，程序会检查各工作树的暂存区、可见的提交历史和忽略规则。已跟踪报 `tracked`，旧历史命中报 `history`。另选新路径，取消跟踪不会抹掉旧提交。
2. 用 `aigit keep status --json` 查看本机声明和轮末登记。规则写到 Git 公共目录的 `info/exclude`，目录写进本机多值配置 `aigit-keep.dir`。同一仓库的各工作树都受保护，自动保存只在声明时选中的工作树运行。`aigit files` 显示留底类别。
3. 每轮结束时按目录比较内容，有变化才新增一版。用 `aigit keep save /notes/` 随时保存，省略目录保存当前工作树绑定的全部留底。空目录没有版本。文件删除和权限变化也会记下。
4. 用 `aigit keep log /notes/` 查完整版本号。`aigit keep restore /notes/ <版本号>` 先保存现状，再还原整个目录并追加版本。操作时暂停其他写入。

每个目录一座裸库，位置为 `<Git 公共目录>/aigit/keep/<目录编号>`。主项目的版本、分支和对象库都不引用它。声明会登记 `aigit-agent.turnEnd.keep` 并安装本机 pre-push 检查，保留原有钩子。待推提交中出现留底路径时拒绝，包括后来又删掉的文件。停用轮末保存用 `aigit keep uninstall`，历史、忽略和推送检查保留，重新登记用 `aigit keep install`。

私密文件优先，留底目录含私密文件时暂停整目录保存。磁盘清理保留相交的缓存块，直接运行 `git clean -X` 或删除工作树仍会删实物。强制暂存、手工改忽略规则和跳过钩子会破坏隔离。已公开的版本不能靠这条声明收回。
