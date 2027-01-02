# aigit-keep

按[简化方案](../plan-native/files-history.md)在本机为目录单独保存历史。每台机器分别声明。

`aigit keep add /notes/` 先安装忽略规则，核对成功后启用。用 `aigit keep save` 手动保存，`aigit keep log /notes/` 查看历史。默认不同步。

## 只在本机保存

默认安装包含 `aigit-keep`。已有仓库可按原配置重跑 `aigit setup`。需要轮末保存时还要接入支持轮末通知的 `aigit-agent` 和宿主。

1. 在要保存的工作目录运行 `aigit keep add /notes/`。先声明再写文件。已有文件先停写，程序会检查各工作树的暂存区、可见的提交历史和忽略规则。已跟踪报 `tracked`，旧历史命中报 `history`。另选新路径，取消跟踪不会抹掉旧提交。
2. 用 `aigit keep status --json` 查看本机声明和轮末登记。规则写到 Git 公共目录的 `info/exclude`，目录写进本机多值配置 `aigit-keep.dir`。同一仓库的各工作树都受保护，自动保存只在声明时选中的工作树运行。`aigit files` 显示留底类别。
3. 每轮结束时按目录比较内容，有变化才新增一版。用 `aigit keep save /notes/` 随时保存，省略目录保存当前工作树绑定的全部留底。空目录没有版本。文件删除和权限变化也会记下。
4. 用 `aigit keep log /notes/` 查完整版本号。`aigit keep restore /notes/ <版本号>` 先保存现状，再还原整个目录并追加版本。操作时暂停其他写入。

每个目录一座裸库，位置为 `<Git 公共目录>/aigit/keep/<目录编号>`。主项目的版本、分支和对象库都不引用它。声明会登记 `aigit-agent.on.keep` 订阅 `turn.end` 并安装本机 pre-push 检查，保留原有钩子。直接从 PATH 运行 `aigit-keep add` 时，钩子使用核实过的程序入口。安装链接换到新版本后仍可使用。旧钩子路径写错时，重新运行同一条声明命令即可更新。待推提交中出现留底路径时拒绝，包括后来又删掉的文件。停用轮末保存用 `aigit keep uninstall`，历史、忽略和推送检查保留，重新登记用 `aigit keep install`。

私密文件优先，留底目录含私密文件时暂停整目录保存。磁盘清理保留相交的缓存块，直接运行 `git clean -X` 或删除工作树仍会删实物。强制暂存、手工改忽略规则和跳过钩子会破坏隔离。已公开的版本不能靠这条声明收回。

## 在自己的机器间同步

每个目录用一座独立的私有裸库。先在已有私有服务器上准备空裸库，分支用 `main`。在两台机器各自选好工作目录，执行同一条声明，再保存。

```sh
aigit keep add /notes/ --sync ssh://git@private.example/keep/notes.git
aigit keep save /notes/
aigit keep status --json
```

也可用 `git@private.example:keep/notes.git` 或本机裸库的绝对路径。只填专用地址，程序拒绝 GitHub、HTTP 和项目已配置的同名地址。SSH 别名和服务实际权限由使用者核实。只在声明时提供 `--sync` 才开启，已声明的目录可以用同一命令补开。地址保存在独立库的 `origin`，项目远端配置不变。

每次手动保存或轮末保存都先记本机变化，再取远端 `main`。没有本机变化也会接收。落后时跟进，改不同文件时合并，离线或推送被抢先时保留本机提交，下次保存重试。远端只在保存时查询，空闲机器下次保存才会跟上。

一次保存先逐个处理全部本机目录，再并行同步保存成功的目录。所有目录的取回和推送共用 **3 秒联网预算**，包括连接后等待对方应答的时间。超时会终止这次 Git 操作及其子进程，按 `offline` 报告。下次保存即使没有新变化也会补推。读取文件、写本机版本、合并和回收进程另计。手动解决冲突时，取回和推送也共用 3 秒。

一个目录断网或含私密文件时，其余目录照常保存和同步。结束时一起报错，命令退出码为 1，JSON 中 `ok` 为 `false`。原有 `error` 给出第一个错误码，新增 `errors` 按声明顺序列出每项的 `dir`、`error` 和 `message`。`saved` 仍是本次新增本机版本的目录数，`conflicts` 仍列出已发现的冲突。轮末也会把出错目录写到标准错误。

### 同一文件两边都改了

`aigit keep status --json` 的 `conflicts` 列出目录和 `local`、`remote` 两个完整版本号。`histories` 给出每个目录的 `store` 和绑定的工作树。冲突时本机文件保留原样，对方版本可从独立库读取，即使 Git 能合并文本也要人选。

1. 用 `git -C "$STORE" diff "$LOCAL" "$REMOTE"` 查看整个目录的差异。用 `git -C "$STORE" show "$REMOTE:item.bin"` 取出对方文件。变量分别填状态里的库路径和版本号。
2. 在工作目录整理出要保留的完整结果，包含两边希望保留的其他文件。可以直接保留本机文件，也可以把对方内容另存再选。
3. 运行 `aigit keep resolve /notes/ "$REMOTE"`。程序重新取远端，版本有变就停下。核对成功后把当前目录作为双方共同的新版本推送。另一台机器下次保存时跟进。

## 手工彻底删除一个文件

普通删除只会记下删除，旧版仍能恢复。要清掉小仓库中 `item.bin` 的全部历史，先停下所有机器上的写入和自动保存，解决冲突并核对各机的 `main` 都是同一个提交。以下只在留底专用库操作，`STORE` 是状态中的库路径，`DIR` 是对应的留底目录绝对路径，`OLD` 是重写前的完整提交号。先记下旧文件各版的对象号，便于最后核对。

1. 在一台机器重写历史。以下命令针对示例文件，换名时按库内相对路径填写，改名过的旧路径也要列入。先核对其他文件和历史，再更新私有远端。仅本机保存时跳过推送及其他机器步骤。

   ```sh
   git -C "$STORE" filter-branch --index-filter 'git rm --cached --ignore-unmatch -- item.bin' -- refs/heads/main
   git -C "$STORE" log main -- item.bin
   git -C "$STORE" push --force-with-lease=refs/heads/main:"$OLD" origin main
   git -C "$STORE" update-ref -d refs/original/refs/heads/main
   ```

   重写后第二条命令的输出应为空。`--all` 此时还会列出备份引用中的旧记录。若远端已经变化，停止推送并先核对新增内容。

2. 其他机器各自更新专用库。旧版本号必须与记录一致，避免覆盖尚未同步的修改。

   ```sh
   git -C "$STORE" fetch --no-tags origin +refs/heads/main:refs/remotes/origin/main
   git -C "$STORE" update-ref refs/heads/main refs/remotes/origin/main "$OLD"
   ```

3. 每台机器删除工作目录中的目标文件，再用 `git --git-dir="$STORE" --work-tree="$DIR" read-tree --reset refs/heads/main` 重建专用索引。核对 `git -C "$STORE" for-each-ref`，清掉仍指向旧历史的备份引用。所有机器和服务器上的裸库都要各自执行以下命令，服务器用自己的库路径。

   ```sh
   git -C "$STORE" reflog expire --expire=now --expire-unreachable=now --all
   git -C "$STORE" gc --prune=now
   git -C "$STORE" log --all -- item.bin
   ```

4. 逐库确认查询为空，其他文件仍能恢复。用 `git -C "$STORE" cat-file -e <旧对象号>` 核对旧提交和独有正文对象已不可读。同一内容被其他文件引用时对象仍在。漏掉的机器可能重新推回旧历史，清完再恢复自动保存。上述步骤只管留底库和工作文件，项目旧提交、宿主记录、外部副本和备份须另查。
