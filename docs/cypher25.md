# Cypher 25 实现计划

本文档描述在现有 `cypher-rs` 基础上实现 Cypher 25 的路线，并记录当前实现状态、接口边界和剩余工作。

## 1. 现状和目标

当前实现的入口是 `parse`、`analyze`、`plan`、`optimize` 和 `cost`。语法由 `src/cypher.pest` 定义，AST 位于 `src/ast.rs`，语义分析位于 `src/sema.rs`，逻辑计划位于 `src/plan.rs`。当前实现覆盖查询和更新子句、Cypher 25 查询扩展、子查询、现代索引与约束语法，以及结构化管理命令。

目标是让 Cypher 25 语句经过统一的解析、AST 保存、语义检查和逻辑计划流程。库执行顺序查询控制算子。普通查询算子、图存储、事务提交、数据库生命周期和权限实际变更由调用方或数据库适配层提供。

解析器按语句选择关键字规则，并拒绝未知版本和重复版本声明。显式旧版本下，已识别的 Cypher 25 专属子句和子查询表达式会在对应关键字处报告版本错误，包括嵌套使用。

## 2. 范围分层

### 2.1 查询语言范围

第一层覆盖可进入查询计划的 Cypher 25 语法。

- `LET`
- `INSERT`
- `REPLACE`
- `WHEN ... THEN ... [WHEN ... THEN ...]* [ELSE ...]`
- `NEXT`
- `FINISH`
- `USE`
- `CALL { ... }` 子查询
- `CALL { ... } IN TRANSACTIONS`
- `CALL { ... } IN CONCURRENT TRANSACTIONS`
- `OPTIONAL CALL`
- `EXISTS { ... }`、`COUNT { ... }` 等子查询表达式
- 现代 `CALL ... YIELD` 组合规则及其作用域检查

### 2.2 图模式和表达式范围

第二层补齐 Cypher 25 对已有查询语法的现代化扩展。

- 新的条件查询与 `CASE` 的作用域、分支列和结果类型规则
- `LET` 的顺序绑定和表达式类型传播
- `USE` 对图选择作用域的影响
- 子查询输入变量、输出列、空结果和嵌套作用域
- `INSERT`/`REPLACE` 的模式限制和绑定行为
- `FINISH` 的终止语义和末尾位置校验
- `NEXT` 的查询分支连接规则

### 2.3 Schema 语句范围

第三层增加现代索引和约束语法，并保留当前旧式语法的兼容性。

- 命名索引及 `IF EXISTS`、`IF NOT EXISTS`
- Range、Text、Point、Fulltext、Vector 索引
- 现代节点和关系约束语法
- `IS NODE KEY`
- `IS UNIQUE`
- `IS NOT NULL`
- 属性类型约束
- 约束名称、目标标签/关系类型和属性列表

### 2.4 管理语句范围

管理语句应作为 AST 中独立的管理命令保存，并在没有数据库管理器时只完成解析、结构化和静态校验。

- `SHOW` 语句及其 `YIELD`、`WHERE`、`RETURN` 管道
- `SHOW DATABASES`、`SHOW TRANSACTIONS`
- `TERMINATE TRANSACTIONS`
- 数据库创建、删除、修改、启动、停止
- 数据库别名创建、删除、修改
- 用户和角色的创建、删除、修改、重命名
- `GRANT`、`DENY`、`REVOKE`

具体管理命令应根据调用方需要分批启用。解析器不应伪造执行结果，也不应把管理命令降低成普通图查询。

## 3. AST 和公共 API 设计

### 3.1 查询结构

在 `Query` 中增加能够表达以下结构的字段或节点。

- 查询分支和 `UNION` 分支的边界
- 子查询的输入列和输出列
- `NEXT` 连接的分支
- `FINISH` 终止标记
- 图选择 `USE` 的表达式
- 条件查询的分支列表和默认分支

现有 `Clause` 枚举保持兼容。新增变体应使用独立结构体保存语义字段，避免把新语法编码成未解析的字符串。

### 3.2 更新和模式命令

扩展 `SchemaCommand` 以区分索引种类、约束种类、名称、存在性修饰符和属性类型。`INSERT` 与 `REPLACE` 使用独立 AST 节点，不能复用 `CreateClause` 的 `unique` 标志来隐藏语义差异。

### 3.3 管理命令

新增 `AdminCommand` 或等价的顶层命令枚举，至少保存命令种类、名称、目标、权限动作和过滤/投影子句。管理命令与普通 `Query` 的计划入口分开，避免 `plan` 对无法执行的命令产生误导性图计划。

### 3.4 版本能力

定义显式的 Cypher 版本类型和能力检查。

- 支持当前版本和 Cypher 25
- 拒绝未知版本或返回明确诊断
- 对版本专属关键字保留上下文关键字行为
- `CYPHER 25` 与每条语句的选项保持独立

## 4. 实现阶段

### 阶段 0：基线和兼容性护栏

- 固化当前测试集和公开 AST 行为
- 建立 Cypher 25 语法清单及每条语法的最小样例
- 增加版本选项的合法性测试
- 为解析、语义、计划和管理命令分别建立测试模块
- 明确哪些语法只保证 parse/analyze，哪些语法保证 plan/optimize/cost

完成标准是现有测试全部通过，并且新增测试能区分旧式语法、Cypher 25 语法和未知版本。

### 阶段 1：查询结构和作用域

- 实现 `LET`、`USE`、`NEXT`、`FINISH`
- 实现条件查询 `WHEN`
- 更新 clause placement 和终止位置检查
- 更新 `sema` 的顺序绑定、分支作用域和类型合并
- 更新 projection analysis、optimizer 和 cost model

完成标准是每个新子句都有成功、失败、嵌套、注释、大小写和转义标识符测试。

### 阶段 2：子查询和过程调用

- 实现 `CALL { ... }` 和嵌套子查询
- 实现 `OPTIONAL CALL`
- 实现事务批处理修饰符
- 实现 `EXISTS { ... }`、`COUNT { ... }` 等子查询表达式
- 明确输入变量捕获、输出列、重复列、空输出和局部变量规则
- 为子查询增加逻辑计划节点，并定义优化器的边界

完成标准是子查询可以在 `MATCH`、`WITH`、`LET`、条件分支和 `FOREACH` 等上下文中组合，并且变量不会泄漏到错误的作用域。

### 阶段 3：更新语句

- 实现 `INSERT`
- 实现 `REPLACE`
- 校验与 `MERGE`、`CREATE`、`SET`、`DELETE` 的组合规则
- 增加对应逻辑计划节点和输出绑定规则
- 更新成本、列分析、显示和 MCP 输出

完成标准是新更新语句能够完成 parse、analyze 和 plan，并在缺少执行器时保持存储无关。

### 阶段 4：索引和约束

- 重构索引 AST，加入索引类型、名称、选项和存在性修饰符
- 增加 Range、Text、Point、Fulltext、Vector 索引命令
- 增加现代约束命令和属性类型表达式
- 保留当前旧式索引/约束语法的解析结果和 `SchemaCommand` 兼容性
- 增加 schema 命令的独立语句校验和计划表示

完成标准是每类 schema 命令都有完整语法、非法组合和旧式兼容测试。

### 阶段 5：管理语句

- 建立独立的管理命令 AST
- 分批实现 `SHOW`、事务管理、数据库管理、用户/角色管理和权限管理
- 为 `SHOW` 的结果列和后续 `YIELD`/`WHERE`/`RETURN` 建立静态列描述
- 提供管理命令的语义诊断和格式化输出
- 明确 `plan`、`optimize` 和 `cost` 对管理命令的返回类型

完成标准是管理命令可以被结构化解析和验证，调用方能够根据 AST 将其交给数据库管理层。

### 阶段 6：工具、文档和发布

- [x] 更新 `README.md` 的支持矩阵
- [x] 更新 `docs/unimplemented.md`，将已完成项目移入 Cypher 25 支持清单
- [x] 更新 MCP 的语句、子句、选项和命令统计
- [x] 增加 AST/诊断/计划的显示测试
- [x] 增加兼容性说明、迁移说明和版本变更记录
- [x] 运行完整 `cargo test`、文档测试和启用 `mcp` feature 的构建

## 5. 计划层次和边界

解析器、AST 和语义分析是所有阶段的前置依赖。逻辑计划只对具有明确存储无关语义的查询和更新节点开放。管理语句先完成结构化解析，不自动生成图数据计划。事务、数据库、权限和索引实际执行由外部适配器实现。

已支持的现代索引命令会将 `OPTIONS` 映射或参数、创建时的 `IF NOT EXISTS` 和删除时的 `IF EXISTS` 保留在逻辑计划中。语义分析检查 `indexProvider` 和 `indexConfig` 的类型、重复选项，以及已知 Vector 设置。选项参数的运行时值和索引提供程序的具体配置由适配器验证。Vector 的旧式平铺维度字段现为 `Option<u64>`，现代嵌套配置保存在 `options` 字段中。显式 Range 索引通过 `properties` 列表保存单属性或复合属性。

调用方在语义分析和计划生成后，可用 `index::execute_index` 将现代索引计划交给 `IndexBackend`。后端负责解析运行时参数，并原子地执行存在性检查和索引变更。普通 `DROP INDEX name` 使用 `NamedIndexKind::Unspecified`，后端按名称查找索引。

每个阶段都应先提交语法和 AST，再提交语义规则，最后提交计划和工具输出。新关键字必须覆盖关键字边界、转义标识符、注释、大小写和错误位置测试。

## 6. 验收标准

- 每个列出的 Cypher 25 语法都有公开 AST 表示或明确的未支持诊断
- 合法语句能够返回稳定、可比较的 AST
- 非法语句在正确的 token 位置返回诊断
- 变量作用域、分支列、类型推断和版本检查有测试覆盖
- 已有 openCypher/旧式 Neo4j 语法测试保持通过
- 计划 API 不会把管理命令误表示为普通图查询
- `CYPHER 25` 只启用已实现的 Cypher 25 能力，未知版本不会静默接受
- 文档、README、MCP 输出和公开 API 与实际实现一致

## 7. 建议的交付顺序

优先完成阶段 0、1 和 2，因为 `LET`、条件查询、`USE`、`NEXT`、`FINISH` 和子查询会改变作用域、分支和计划结构。随后完成阶段 3 的更新语句，再完成阶段 4 的 schema 语句。阶段 5 的管理语句最后交付，以便先稳定公共 AST、版本能力和诊断模型。

## 8. 与现有 openCypher 的冲突和兼容原则

Cypher 25 计划中混合了语言扩展和 Neo4j 管理方言。`SHOW`、数据库/用户/角色管理、权限命令以及部分索引类型不应被标记为纯 openCypher 语法，应通过方言或能力开关暴露，并在文档中单独标注。

实现时需要处理以下语法冲突。

- `CALL { ... }` 与当前过程调用 `CALL name(...)` 共用 `CALL` 前缀。解析器应先区分左花括号和过程名，不能把子查询降级为过程名。
- `EXISTS { ... }`、`COUNT { ... }` 与当前函数调用/模式表达式共用表达式位置。应在表达式解析层增加明确的子查询分支，并保留现有函数调用行为。
- 条件查询的 `WHEN ... THEN ... ELSE ...` 与现有 `CASE WHEN ... THEN ... END` 共用关键字。区分点应是查询层和表达式层的语法上下文，而不是增加两个含义相同的 AST 节点。
- `CREATE` 既是现有更新子句的开头，也是现代 schema 命令的开头。schema 命令必须在顶层完整识别，普通查询中的 `CREATE` 仍进入现有 clause 规则。
- `FINISH` 和 `NEXT` 会改变当前 `clause+`、`UNION`、分号和多语句边界规则。它们需要新的查询结构校验，不能简单追加到 `clause` 列表。
- 显式 `CYPHER 3.x`、`4.x` 和 `5.x` 允许将 `LET`、`USE`、`NEXT`、`INSERT` 用作普通标识符。`CYPHER 25` 和省略版本时在这些位置要求反引号。`REPLACE` 和 `FINISH` 是上下文关键字，各版本均可在标识符位置使用，例如 `replace()` 函数。反引号标识符适用于各版本。

默认模式接受当前仓库支持的 openCypher、旧式 Neo4j 子集和 Cypher 25 扩展。同一批次中，每条语句按自己的版本声明选择关键字规则。Neo4j 管理语句的独立方言配置见管理语句范围。

## 9. 当前实现进度

- [x] `LET` 的语法、AST、顺序绑定、语义检查和逻辑计划
- [x] `LET` 的多绑定、嵌套表达式、转义标识符和旧关键字兼容测试
- [x] `LET` 同一子句重复绑定校验
- [x] `USE` 的语法、AST、查询管道保留和转义标识符测试
- [x] `WHEN` 分支和 `ELSE` 的解析、AST、语义检查测试
- [x] `FINISH` 的语法、终止位置校验和独立逻辑节点。计划保留输入操作和成本，输出为空
- [x] `NEXT` 的语法、AST 和计划层边界
- [x] `NEXT` 作为 `WHEN` 分支分隔符
- [x] `INSERT` 的模式解析、语义检查和创建计划复用
- [x] `REPLACE` 的模式解析、语义检查和计划层边界
- [x] `CALL { ... }` 子查询的 AST、语义检查和计划节点
- [x] `CALL ... YIELD` 重复输出绑定校验
- [x] 子查询外层变量读取和内层绑定隔离测试
- [x] CALL 子查询和 OPTIONAL CALL 子句位置校验
- [x] OPTIONAL CALL 子查询重复输出列校验
- [x] `EXISTS`/`COUNT` 子查询表达式作用域隔离测试
- [x] `OPTIONAL CALL` 的过程调用入口和兼容测试
- [x] `OPTIONAL CALL { ... }` 子查询入口
- [x] `CALL { ... } IN TRANSACTIONS` 和 `IN CONCURRENT TRANSACTIONS` 的结构化 AST 入口
- [x] 事务子查询计划显示批次大小和并发标志
- [x] 事务批次大小必须为正数的语义校验
- [x] 事务子查询重复输出列校验
- [x] `IN TRANSACTIONS OF <size> ROWS` 完整批次语法
- [x] `EXISTS { ... }` 和 `COUNT { ... }` 子查询表达式
- [x] 子查询表达式内部子句位置校验
- [x] 子查询表达式内部子句解析和 AST 保存
- [x] `EXISTS`/`COUNT` 子查询表达式内部子句回归覆盖
- [x] `CYPHER 25` 与新增语法组合的回归测试
- [x] `CYPHER` 版本白名单和未知版本诊断
- [x] `USE` 图选择的显式逻辑计划节点
- [x] `USE` 查询部分首位置校验
- [x] `WHEN` 的条件计划节点、分支计划、成本和依赖分析
- [x] `WHEN` 分支输出列数量一致性校验
- [x] `WHEN` 分支外层读取和内部绑定隔离测试
- [x] `WHEN` 分支内部子句位置校验
- [x] `WHEN` 和 `ELSE` 分支重复输出列名校验
- [x] `WHEN` 分支命名输出列一致性校验
- [x] `WHEN` 分支计划层输出列名一致性校验
- [x] `WHEN` 与 `ELSE` 输出列名不一致的计划错误测试
- [x] `WHEN` 分支 `WITH` 投影列名一致性测试
- [x] 条件分支列名错误的稳定显示文本测试
- [x] 条件计划错误类型在计划 API 中公开
- [x] 嵌套 `WHEN` 分支测试
- [x] `SHOW DATABASES` 和 `SHOW TRANSACTIONS` 管理 AST 入口
- [x] `SHOW DATABASE[S]` 支持按名称或字符串参数筛选，并支持 `SHOW DEFAULT DATABASE` 和 `SHOW HOME DATABASE`。解析和语义分析使用对应的数据库目录列校验 `YIELD`、`WHERE` 和 `RETURN`。
- [x] `SHOW INDEXES` 和 `SHOW CONSTRAINTS` 管理 AST 入口
- [x] `SHOW INDEX[ES]` 支持 `ALL`、`RANGE`、`LOOKUP`、`FULLTEXT`、`TEXT`、`POINT` 和 `VECTOR`，将类型筛选传给管理后端。扩展目录列通过 `YIELD` 请求。
- [x] `SHOW CONSTRAINT[S]` 支持所有、唯一性、键、属性存在性和属性类型筛选。管理后端接收约束类型和可选的节点或关系范围，扩展目录列通过 `YIELD` 请求。
- [x] `SHOW` 管理命令的语句隔离校验
- [x] `SHOW ... YIELD` 管理结果投影 AST
- [x] `SHOW ... YIELD ... WHERE` 管理结果过滤 AST 和类型检查
- [x] `SHOW ... YIELD ... RETURN` 管理结果投影 AST 和类型检查
- [x] `SHOW` 结果的 `ORDER BY`、`SKIP`、`LIMIT` 修饰符
- [x] `TERMINATE TRANSACTIONS` 管理 AST 入口
- [x] `SHOW TRANSACTION[S]` 保留显式事务 ID、参数和结果投影，并复用事务目标类型校验。在临时 Neo4j Community 2026.06 数据库中验证列表参数仅返回指定事务及其投影别名
- [x] 独立 `TERMINATE TRANSACTION[S]` 支持传递事务 ID、ID 列表或参数。语义分析检查目标类型，缺少目标时拒绝执行。在临时 Neo4j Community 2026.06 数据库中验证参数指定的事务被终止，同库的对照事务继续运行
- [x] `SHOW USERS` 和 `SHOW ROLES` 管理结果 AST 入口
- [x] `SHOW [ALL|POPULATED] ROLE[S]` 支持 `WITH USER[S]`、`WITH AUTH RULE[S]` 和 Cypher 25 的 `AS COMMAND[S]`。管理后端接收查询选项，解析和语义分析按选项校验目录列。
- [x] `SHOW USER[S] [WITH AUTH]` 和 `SHOW CURRENT USER` 传给管理后端，各自校验结果列。`tags` 通过 `YIELD` 请求，`provider` 和 `auth` 由 `WITH AUTH` 提供。
- [x] `CREATE DATABASE` 和 `DROP DATABASE` 管理 AST 入口
- [x] `ALTER DATABASE`、`START DATABASE` 和 `STOP DATABASE` 管理 AST 入口
- [x] `CREATE/DROP USER` 和 `CREATE/DROP ROLE` 管理 AST 入口
- [x] `GRANT`、`DENY`、`REVOKE` 基础权限 AST 入口
- [x] 数据库创建/删除的 `IF NOT EXISTS`、`IF EXISTS` 修饰符
- [x] `CREATE/DROP/START/STOP DATABASE` 支持参数化数据库名称和 `WAIT [n [SEC|SECOND|SECONDS]]`、`NOWAIT`。管理后端收到显式等待方式，分发前校验已知名称参数的类型。
- [x] `CREATE [OR REPLACE] [COMPOSITE] DATABASE` 保留默认 Cypher 版本和 `OPTIONS`。标准数据库支持 `TOPOLOGY` 的字面量与参数副本数，后端分发前校验已知参数类型。
- [x] `ALTER DATABASE` 将访问模式、拓扑、默认 Cypher 版本和配置项变更传给管理后端，支持参数化名称、`IF EXISTS` 和等待方式。
- [x] `DROP [COMPOSITE] DATABASE` 将 `RESTRICT`、`CASCADE ALIAS[ES]`、`DUMP DATA` 和 `DESTROY DATA` 传给管理后端，并支持与存在性和等待选项组合。数据选项按 Neo4j Community 2026.06 的实测语法要求 `DATA`。
- [x] `SHOW ALIASES` 管理 AST 入口
- [x] `SHOW ALIAS[ES] [name] FOR DATABASE` 支持按限定别名或字符串参数筛选。语义分析校验目录列，并允许通过 `YIELD` 请求 `properties`、`driver` 和 `defaultLanguage` 等扩展列。
- [x] `CREATE ALIAS` 和 `DROP ALIAS` 管理 AST 入口
- [x] `ALTER ALIAS` 管理 AST 入口
- [x] 本地数据库别名的 `CREATE ALIAS … FOR DATABASE`、`ALTER ALIAS … SET DATABASE` 和 `DROP ALIAS … FOR DATABASE` 支持限定名称和字符串参数，并将目标、属性映射及存在性修饰符传给管理后端。
- [x] `SHOW SETTINGS` 管理 AST 入口
- [x] `SHOW SETTING[S]` 支持逗号分隔的字符串名和返回字符串或字符串列表的表达式。管理后端接收筛选条件，语义分析根据 `YIELD` 校验目录列和已知参数类型。
- [x] `SHOW PRIVILEGES` 管理 AST 入口
- [x] `SHOW SUPPORTED PRIVILEGES`、`SHOW [ALL] PRIVILEGES` 及角色、用户主体筛选支持 `AS COMMANDS` 和 `AS REVOKE COMMANDS`，并按输出形式校验权限目录列。
- [x] 权限主体名称支持字符串标识符和参数，已知非字符串参数会在管理后端分发前拒绝。`SHOW SUPPORTED PRIVILEGES` 使用独立的权限目录列集合。
- [x] `SHOW PROCEDURES` 和 `SHOW FUNCTIONS` 管理 AST 入口
- [x] `SHOW FUNCTION[S]` 支持 `ALL`、`BUILT IN` 和 `USER DEFINED`。函数与过程查询支持 `EXECUTABLE [BY CURRENT USER | BY username]`，并按 `YIELD` 校验目录列。
- [x] `SHOW SERVERS` 管理 AST 入口
- [x] 版本专属关键字的词法级隔离
- [x] 版本前缀的语法级能力校验
- [x] 重复 `CYPHER` 版本声明拒绝
- [x] 重复 `CYPHER` 配置键拒绝
- [x] 重复 `EXPLAIN`/`PROFILE` 选项拒绝
- [x] 重复 `USING PERIODIC COMMIT` 选项拒绝
- [x] 显式旧版本拒绝 Cypher 25 专属子句
- [x] 显式旧版本拒绝子查询表达式
- [x] 显式旧版本拒绝 `USE`、子查询和 `INSERT` 扩展
- [x] 显式旧版本拒绝 `WHEN` 条件查询扩展
- [x] 无版本前缀时保持当前扩展兼容行为测试
- [x] `NEXT` 独立查询计划节点
- [x] `NEXT` 成本模型回归测试
- [x] `RETURN … NEXT` 的分段解析、查询与子查询的列作用域和投影分页计划
- [x] `NEXT` 与 `WHEN` 组合时保留输入计划，并向下一段传递分支的显式输出列
- [x] 花括号内的 `THEN` 和 `ELSE` 支持 `NEXT` 连接的查询段。语义分析保留外层绑定，分支局部变量经投影传递
- [x] 顶层 `NEXT` 与 `UNION` / `UNION ALL` 组合。逻辑计划将上一段的结果表提供给各分支，校验传给下一段的列，并计入共享输入的成本
- [x] `CALL`、`OPTIONAL CALL`、事务子查询与花括号条件分支复用 `NEXT` 和 `UNION` 的计划规则。`EXISTS` 和 `COUNT` 子查询表达式保留组合语法的 AST 并检查分支作用域
- [x] `NEXT` 的查询控制语义与执行器集成。上游执行完毕后再传递结果表，`UNION` 各分支共享一次执行得到的结果，花括号可嵌套独立的顺序查询。返回零行的结果表原样传递，无结果段执行完毕后以一行空绑定启动下一段，上游失败会停止执行。
- [x] 显式 `CYPHER 25` 中，包含 `NEXT` 的 `CALL` 子查询要求变量作用域声明。支持 `CALL ()`、`CALL (变量列表)` 和 `CALL (*)`。无版本前缀保留原有裸 `CALL { … }` 扩展。
  后端通过 `execution::execute` 接收计划，使用 `ExecutionContext::execute` 执行子计划。后端负责表达式、普通算子、`CALL` 和 `WHEN` 的逐行相关绑定以及事务生命周期。
- [x] 子查询输出列重复名称校验和外部输出绑定
- [x] 事务子查询的整数并发数、`ON ERROR CONTINUE/BREAK/FAIL` 和 `REPORT STATUS` 解析、校验及计划保留
- [x] 事务批次大小与并发数支持参数。批次大小须为正整数。并发参数为 `0` 时使用可用 CPU 数，为负整数时从可用 CPU 数减去其绝对值，最少保留一个并发槽位。并发字面量须为正整数。
- [x] `ON ERROR RETRY` 的重试时长与失败后动作，以及 `DISJOINT BY NONE/AUTO/(…)` 的解析、语义校验和逻辑计划
- [x] 事务批处理的执行器集成。`execution::execute` 支持顺序与有并发上限的批次、默认 1000 行批次、`CONTINUE`、`BREAK`、`FAIL`、指数退避 `RETRY` 和 `REPORT STATUS`。`DISJOINT BY` 依据后端求得的锁键隔离冲突批次，`AUTO` 使用后端根据索引推断的表达式。
  后端实现 `TransactionBackend`，并在 `QueryBackend::execute_transaction_subquery` 中调用 `ExecutionContext::execute_transactions`。实际事务、错误分类、表达式求值和状态映射由后端提供。并发批次在重试退避时让出执行槽位，冲突键占用持续到批次执行结束。收到 `BREAK` 或 `FAIL` 的执行结果后停止派发并唤醒等待重试的批次。已经进入后端的事务按当前尝试完成提交或回滚。返回行保持输入批次顺序。
- [x] 批处理要求隐式外层事务。输入求值结束后，执行器通过 `TransactionBackend::outer_transaction_has_writes` 检查外层事务的未提交写入，有写入时拒绝启动批次。已提交的内部事务可以接续执行其他批处理。
- [x] 后端可用 `TransactionBackend::transaction_worker_limit` 限制单次事务子查询同时持有的工作线程。上限涵盖正在执行的批次和等待重试的批次。
- [x] 后端可用 `TransactionBackend::transaction_cancellation` 提供查询取消信号。执行器停止派发，释放等待重试的批次，并在后端操作返回后、提交前检查取消。已提交的批次仍然有效。
- [x] 未实现事务批处理钩子的普通 `QueryBackend` 会返回明确的 `InvalidTransactionOption`，不会把 `SubqueryInTransactions` 误交给普通算子执行。
- [x] 事务子查询在逻辑计划中区分返回行的调用和仅执行更新的调用。返回列及其推断类型进入后续作用域，仅执行更新的调用保留外层行并隔离内部绑定
- [x] `INSERT` 接入图执行器。默认复用后端的 `CREATE` 算子，后端也可覆盖 `QueryBackend::execute_insert`。解析器要求有向单类型关系和字面量属性映射，映射中的值可以使用参数。语义分析拒绝在同一 `INSERT` 子句中引用新建实体自身或其他模式中新建实体，允许引用更早子句产生的实体。列表谓词、模式表达式、`EXISTS` 和 `COUNT` 等嵌套属性表达式会保留正确的外层依赖，并隔离局部迭代变量。
- [x] `REPLACE` 暴露独立的 `QueryBackend::execute_replace` 执行钩子。库不提供默认存储行为，未实现钩子的后端会收到明确错误。
- [x] `INSERT` 和 `REPLACE` 独立逻辑计划节点
- [x] `INSERT` 和 `REPLACE` 成本模型回归测试
- [x] `INSERT` 和 `REPLACE` 模式属性的输入依赖分析
- [x] `INSERT` 多标签的 `&` 语法，以及 `INSERT` / `REPLACE` 的既有输入绑定与通配符输出列跟踪
- [x] 现代索引计划的执行分派与适配器接口
- [x] 在临时 Neo4j Community 2026.06 实例验证复合 Range 索引的创建与重复创建，以及 Vector 索引的创建与重复按名删除
- [x] 在临时 Neo4j Community 2026.06 实例验证 Text、Point 和关系 Fulltext 索引的创建、删除及运行时 `OPTIONS` 参数，并核对目录中的提供程序和配置值
- [x] 基础 Vector 索引入口和 `DIMENSIONS` 选项
- [x] Vector 索引计划节点
- [x] Vector 索引 `SIMILARITY_FUNCTION` 选项
- [x] Vector 索引 `IF NOT EXISTS` 修饰符
- [x] Vector 索引维度和相似度函数静态校验
- [x] 基础 Text 索引入口
- [x] 基础 Point 索引入口
- [x] 基础 Range 索引入口
- [x] 基础 Fulltext 索引入口
- [x] Fulltext 索引 `IF NOT EXISTS` 修饰符
- [x] 复合命名索引和 Fulltext 索引重复属性校验
- [x] Text、Point、Range、Fulltext 索引计划入口
- [x] 现代索引计划类型区分测试
- [x] 现代索引计划显示类型测试
- [x] 现代索引计划成本回归测试
- [x] 现代索引计划依赖分析回归测试
- [x] 现代索引按名称删除语法
- [x] 现代索引删除 `IF EXISTS` 修饰符
- [x] 现代索引删除类型在 AST 中保留
- [x] 现代索引删除类型在计划中保留
- [x] 基础命名索引语法 `CREATE INDEX name FOR (n:Label) ON (n.property)` 和 `DROP INDEX name`
- [x] 旧式和现代复合索引重复属性校验
- [x] 复合命名索引属性列表
- [x] 命名索引 `IF NOT EXISTS` 和 `IF EXISTS` 修饰符
- [x] 基础命名节点唯一约束语法
- [x] 命名节点唯一约束计划节点
- [x] 命名节点属性存在性约束 `IS NOT NULL`
- [x] 命名节点键约束 `IS NODE KEY`
- [x] 命名关系属性存在性约束
- [x] `DROP CONSTRAINT name` 命名约束删除语法
- [x] 命名约束 `IF EXISTS` 修饰符
- [x] 命名约束删除计划节点
- [x] 已支持的 Vector、Text、Point、Fulltext 和 Range 索引命令的 `OPTIONS` 映射和参数
- [x] `admin::execute_admin_statements` 在整批通过语义校验后按源顺序分发各语句及其 `CYPHER` 选项。后端报错时停止分发，已执行命令的效果由后端事务决定。
- [x] `admin::execute_admin_statements_with_details` 返回从 1 开始的失败语句编号。后端执行失败时，错误还包含此前各语句返回的结果。
- [x] `AdminBackend::parameter_type` 为管理命令的单条和批量预检提供已知参数类型。类型未知的参数由后端在执行时校验。
- [x] 完整管理方言执行集成。`AdminBackend` 覆盖当前所有管理 AST 变体，单条和批量入口完成语义预检后按源顺序传递 `CYPHER` 选项。数据库生命周期、别名、用户、角色和权限的实际变更由后端实现。
- [x] `admin::execute_admin` 对独立管理命令执行语义检查，并将 AST 和 `CYPHER` 选项传给管理后端
- [x] `SHOW INDEXES YIELD *` 的 AST 标记和索引目录列校验。在临时 Neo4j Community 2026.06 数据库中验证通配投影和显式投影均返回 `name` 和 `options`，并核对 Point 索引配置
- [x] 基础 `SHOW` 管理结果列元数据
- [x] `SHOW YIELD` 未知结果列校验
- [x] `SHOW RETURN` 未知结果列校验
- [x] `SHOW ORDER BY` 未知结果列校验
- [x] `SHOW … RETURN … ORDER BY` 解析投影别名并使用其类型检查排序表达式
- [x] `SHOW` 在 `RETURN DISTINCT` 或聚合投影后限制排序作用域，允许复用投影表达式并拒绝额外的聚合调用
- [x] `SHOW` 排序比较投影表达式时忽略复合表达式内无命名空间函数名的大小写差异。子查询的内部语句按 AST 结构比较。
- [x] `SHOW SKIP/LIMIT` 整数类型校验
- [x] `SHOW … YIELD` 后、`WHERE` 或 `RETURN` 前的排序和分页单独传给管理后端。`OFFSET` 与 `SKIP` 共用分页字段。
- [x] `SHOW WHERE` 未知结果列校验
- [x] `SHOW RETURN/ORDER BY` 表达式列校验
- [x] 所有 `SHOW` 类型结果列元数据覆盖测试
- [x] 管理命令拒绝进入普通图查询计划的边界测试
- [x] 数据库、用户和权限命令的计划边界测试
- [x] `mcp` feature 全量构建和测试验证
- [x] MCP 管理命令 AST 统计回归测试
- [x] MCP 对 `LET` 和 `WHEN` 的 Cypher 25 接口回归测试
- [x] MCP 对 Cypher 25 子查询和现代 Schema AST 的回归测试
- [x] MCP 的 Cypher 版本能力拒绝测试
- [x] MCP 的 Cypher 25 语义分析接口测试
- [x] MCP 的 Cypher 25 成本、优化和列分析接口测试
- [x] MCP 的 Cypher 25 `EXPLAIN` 流程测试
- [x] MCP 管理命令计划边界错误输出测试
- [x] MCP 管理命令错误响应格式测试
- [x] MCP Cypher 25 Schema 语义错误响应测试
- [x] MCP 重复 `CYPHER` 配置键错误响应测试
- [x] MCP 重复 `USING PERIODIC COMMIT` 错误响应测试
- [x] MCP 重复 `EXPLAIN`/`PROFILE` 错误响应测试
- [x] MCP `EXPLAIN` 管理命令计划边界测试
- [x] MCP `PROFILE` 管理命令计划边界测试
- [x] MCP 优化接口管理命令计划边界测试
- [x] MCP 成本接口管理命令计划边界测试
- [x] MCP 列分析接口管理命令计划边界测试
- [x] MCP 管理命令语义分析结果测试
- [x] `SHOW ... YIELD` 管理结果列作用域分析
- [x] `SHOW ... YIELD` 结果列与分页类型分析测试
- [x] `SHOW ... YIELD` 别名作用域分析测试
- [x] `SHOW ... YIELD` 重复输出绑定拒绝
- [x] `SHOW ... YIELD` 绑定大小写敏感性测试
- [x] MCP 重复 `SHOW YIELD` 绑定错误响应测试
- [x] MCP 重复 `SHOW YIELD` 别名错误响应测试
- [x] MCP `SHOW ... YIELD` 别名作用域测试
- [x] MCP `SHOW ... YIELD` 别名排序分析测试
- [x] MCP `SHOW ... YIELD` 别名分页分析测试
