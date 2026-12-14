//! 输入法引擎的抽象。协议层([`crate::engine`])只依赖它,不知道背后是 librime 还是测试替身。
//!
//! 约定(与 librime 的行为一致):
//! - 会话用不透明的 `u64` 标识,由 [`Ime::create_session`] 分配。
//! - 选词([`Ime::select`])用全表下标。选中的候选可能立刻上屏,也可能留在组合里等剩余部分:
//!   librime 的部分选词是后者(预编辑变成"已选文字加剩余拼音",退格可以撤销),上屏只有最后一次选词才出现。
//!   已选的文字在预编辑开头,长度见 [`ImeContext::sel_start`];协议层据此把它取出来,按协议当场上屏。
//! - 上屏文字由 [`Ime::take_commit`] 取走,取走后清空。

/// 一次查询得到的组合状态。字段里的文字都是用户输入的内容,不得写入日志。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImeContext {
    /// 预编辑:拼音,部分选词之后还包含已选的文字。
    pub preedit: String,
    /// 预编辑里的光标位置,UTF-8 字节偏移。
    pub cursor: u32,
    /// 预编辑开头已经选定的文字的字节数(部分选词之后)。没有已选文字时为 0。
    pub sel_start: u32,
    /// 方案里的页大小。
    pub page_size: u32,
    /// 组合是否非空。
    pub composing: bool,
    /// 全表候选(数量有上限)。
    pub candidates: Vec<String>,
}

pub trait Ime: Send + Sync {
    /// 新建会话。失败返回 `None`。
    fn create_session(&self) -> Option<u64>;
    fn destroy_session(&self, id: u64);
    /// 处理一个按键。返回引擎是否处理了它。
    fn process_key(&self, id: u64, keycode: u32, mask: u32) -> bool;
    /// 取走已上屏的文字。没有则 `None`。
    fn take_commit(&self, id: u64) -> Option<String>;
    /// 当前组合和候选。会话不存在时返回 `None`;没有组合时 `composing` 为假。
    fn context(&self, id: u64) -> Option<ImeContext>;
    /// 选全表里的第 `index` 个候选。下标无效返回 `false`。
    fn select(&self, id: u64, index: usize) -> bool;
    /// 清空组合,不上屏。
    fn clear(&self, id: u64);
    /// 输入法软件自己的信息(版本、数据版本),写进能力声明的 `software.pinshuo.dev/*`。取不到的字段留空。
    fn software_info(&self) -> crate::software::SoftwareInfo {
        crate::software::SoftwareInfo::default()
    }
}
