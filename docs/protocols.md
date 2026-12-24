# 协议与兼容性

## 版本与参数

从 [Mojang 版本清单](https://piston-meta.mojang.com/mc/game/version_manifest_v2.json) 获取版本描述地址。清单条目的摘要对应版本描述文件。沿 inheritsFrom 找到父版本并从根到子版本合并，保留父版本提供的客户端 jar，处理显式 jar 覆盖和依赖冲突。规则列表缺省时允许，有列表时由最后匹配的规则决定。先求值再展开参数，保留每个参数的边界。旧版本还使用 minecraftArguments。

## 文件与原生库

优先使用 downloads 中的相对路径、URL、大小和 SHA-1。Maven 坐标由组、名称、版本、可选分类符和扩展名组成。资源对象以散列前两位分目录，virtual 与 map_to_resources 控制逻辑名称映射。旧原生库按 natives 的平台映射选择 classifiers 并处理 extract.exclude 前缀。现代 natives-* 也参与 classpath。普通 JNI 分类符有独立的装载逻辑。

## 账号和运行时

Java 的组件名、主版本和平台共同决定运行时。部署时需处理文件、目录、链接与可执行位。Microsoft 设备授权后依次交换 Xbox Live、XSTS 和 Minecraft 会话，再读取个人资料。访问令牌和刷新令牌都属于私密数据。

## 加载器

[Fabric](https://meta.fabricmc.net/) 和 [Quilt](https://meta.quiltmc.org/) 提供继承原版的版本描述。Forge 发行信息来自 [promotions](https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json) 及 Maven。NeoForge 使用[独立的 Maven 版本列表](https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml)，按点分段匹配。旧安装器可能内嵌 versionInfo 和客户端库。现代安装器包含数据表、工具库和有序处理器，客户端执行需过滤 sides，解析目标文件并校验输出。
