//! 被控端的远程终端（协议见 `airhand_proto::terminal`）：协议层的事都在这里，平台只管开伪终端（[`Shells`]）。
//!
//! * [`TermHost`]：被控端所有的终端，整个被控端服务一份（平台建好，[`super::Platform::terminals`] 交给终端会话）。
//!   终端和会话的寿命无关。被控端可以查看输出，不参与远端的确认和流量控制；
//! * [`SessionTerms`]：一个终端会话接着的终端。断开、失联、任务被取消（`Drop`）都只放开它们，等同一中转上的同一身份接回。
//!
//! 每个终端三个线程（伪终端的读写都是阻塞的）：读输出、写输入（和改大小）、等里面的程序退出。读到的输出放进一个缓冲区
//! （`State`），会话里的一个任务（`pump`）按窗口（`WINDOW`）发给控制端。确认不再删除历史：
//!
//! ```text
//!   start（最早保留的）   acked（确认到这里）      sent（发到这里）      end（读到这里）
//!   |—— 可重放的历史 ————|—— 没确认（≤ WINDOW）——|—— 读了、还没发 ————|
//! ```
//!
//! 连着的时候"读了、还没发"的超过 [`READ_AHEAD`] 就不再读（终端里的程序写不进去就等着）；断开的时候一直读，
//! 缓冲区超过 `KEEP` 就丢掉最早的：不让程序卡住，接回来时补上最近的输出。

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::Duration;

use airhand_proto::handshake::PublicKey;
use airhand_proto::session::HostMsg;
use airhand_proto::terminal::{
    AvailableTerm, CHUNK, KEEP, MAX_TERMINALS, Resume, TermError, TermEvent, TermRequest, TermSize,
    TermToken, WINDOW,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};
use tracing::{debug, info, warn};

use super::queue::{Outbox, SendError};
use crate::tasks::OwnedTask;

/// 一台被控端最多同时有这么多个终端（开着的、断线后留着的都算）
pub const MAX_HOST_TERMINALS: usize = 64;
/// 连着的时候读了、还没发出去的输出最多这么多：再多就不读了（见模块说明）
pub const READ_AHEAD: u64 = 64 * 1024;
/// 程序退出之后最多等这么久，把伪终端里剩下的输出读完（Unix 上后台进程拿着伪终端时读不到结尾）
const DRAIN: Duration = Duration::from_secs(1);
/// 写输入的线程最多排着这么多条（输入、改大小）。排满了（程序一直不读输入）丢掉
const FEED_QUEUE: usize = 256;
/// 控制通道排满了，隔这么久再试
const FULL_RETRY: Duration = Duration::from_millis(20);

/// 平台开终端用的（桌面版：伪终端 + 登录的用户的 shell）
pub trait Shells: Send + Sync + 'static {
    /// 开一个 `size` 大小的终端，跑登录的用户的 shell。在阻塞的线程上调用（可以慢）
    fn spawn(&self, size: TermSize) -> Result<Pty, SpawnError>;
}

/// 开好的终端。读写都是阻塞的，各在自己的线程里
pub struct Pty {
    /// 终端的输出。读到结尾（0）或出错：伪终端关了
    pub reader: Box<dyn Read + Send>,
    /// 往终端里写（键盘输入）
    pub writer: Box<dyn Write + Send>,
    pub control: Arc<dyn PtyControl>,
}

/// 终端里的程序
pub trait PtyControl: Send + Sync {
    /// 改终端的大小
    fn resize(&self, size: TermSize) -> std::io::Result<()>;
    /// 等程序退出，返回退出码（阻塞，只调用一次）。退出之后伪终端的读要能读到结尾
    /// （Windows 的 ConPTY 要在这里关掉伪终端）
    fn wait(&self) -> Option<i32>;
    /// 结束程序（挂断）。可以调用好几次，程序已经退出了也没关系。之后读端要很快读到结尾（读线程一直在读，
    /// 读到结尾才退出）
    fn kill(&self);
}

/// 开不了终端
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnError {
    pub error: TermError,
    /// 给排查问题用的技术信息（英文）
    pub detail: Option<String>,
}

impl SpawnError {
    pub fn new(error: TermError) -> Self {
        Self {
            error,
            detail: None,
        }
    }

    /// 启动 shell 失败
    pub fn failed(e: impl std::fmt::Display) -> Self {
        Self {
            error: TermError::SpawnFailed,
            detail: Some(e.to_string()),
        }
    }
}

/// 一个终端连在哪个会话上
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Attach {
    session: u64,
    id: u32,
}

/// 终端的输出和状态（见模块说明）
#[derive(Default)]
struct State {
    /// `start..end` 的输出
    buf: VecDeque<u8>,
    start: u64,
    /// 当前连接的窗口下沿和上沿。新屏幕可以从早于上一次确认的位置开始重放。
    acked: u64,
    sent: u64,
    /// 曾经确认到的最远位置，切换屏幕时用于抑制重复应答
    high_water: u64,
    size: TermSize,
    /// 读到了结尾（伪终端关了）
    eof: bool,
    /// 程序退出了：退出码
    exit: Option<Option<i32>>,
    /// 程序退出了、剩下的输出也读完了（或者等够了）：发完输出就告诉控制端
    done: bool,
    /// 结束了（关掉、踢人）：不再发输出
    killed: bool,
    attached: Option<Attach>,
}

impl State {
    fn end(&self) -> u64 {
        self.start + self.buf.len() as u64
    }

    /// 连着时不能丢掉还要发送或确认的字节；断开时只留最近 KEEP 字节，不能让程序卡在写输出上。
    fn trim(&mut self) {
        let mut cut = self.end().saturating_sub(KEEP as u64);
        if self.attached.is_some() {
            cut = cut.min(self.acked);
        }
        if cut > self.start {
            self.buf.drain(..(cut - self.start) as usize);
            self.start = cut;
        }
    }

    fn attached_to(&self, a: Attach) -> bool {
        !self.killed && self.attached == Some(a)
    }
}

/// 写输入的线程要做的
enum Feed {
    Data(Vec<u8>),
    Resize(TermSize),
}

/// 中转由本机指定，不能由控制端选择。同一中转的同一代会话共享一个 `Arc`（见 `Registry`）。
#[derive(Clone)]
struct Owner {
    relay: Arc<str>,
    controller: PublicKey,
}

/// 一个终端
struct Term {
    token: TermToken,
    number: u32,
    owner: Owner,
    name: String,
    control: Arc<dyn PtyControl>,
    feed: std::sync::mpsc::SyncSender<Feed>,
    state: Mutex<State>,
    /// 读线程等着读的地方、退出线程等着读完的地方
    cond: Condvar,
    /// 叫醒发输出的任务
    wake: Notify,
}

impl Term {
    fn owned_by(&self, owner: &Owner) -> bool {
        Arc::ptr_eq(&self.owner.relay, &owner.relay) && self.owner.controller == owner.controller
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 状态变了：叫醒读线程、退出线程和发输出的任务（接回去的时候旧会话的任务可能还在等：都叫醒，
    /// 它们先登记了等待再看状态，不会错过）
    fn changed(&self) {
        self.cond.notify_all();
        self.wake.notify_waiters();
    }

    /// 本机可以随时结束它。远端只有仍然连在它上面的会话才能结束它。
    fn kill(&self, by: Option<Attach>) -> bool {
        {
            let mut s = self.lock();
            if s.killed || (by.is_some() && s.attached != by) {
                return false;
            }
            s.killed = true;
            s.buf.clear();
        }
        self.changed();
        self.control.kill();
        true
    }
}

/// 读输出的线程（见模块说明）。终端结束了也一直读到结尾，读到的扔掉：Windows 的 ConPTY 输出没人读的话关不掉
/// （平台的读端要在程序结束之后读得到结尾，见 [`PtyControl::wait`]）
fn read_output(term: Arc<Term>, mut reader: Box<dyn Read + Send>) {
    let mut chunk = vec![0u8; CHUNK];
    loop {
        {
            let mut s = term.lock();
            while !s.killed && s.attached.is_some() && s.end() - s.sent >= READ_AHEAD {
                s = term.cond.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        }
        let n = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                debug!("terminal output ended: {e}");
                break;
            }
        };
        {
            let mut s = term.lock();
            if s.killed {
                continue;
            }
            s.buf.extend(&chunk[..n]);
            s.trim();
        }
        term.changed();
    }
    term.lock().eof = true;
    term.changed();
}

/// 写输入的线程
fn write_input(
    control: Arc<dyn PtyControl>,
    mut writer: Box<dyn Write + Send>,
    feed: std::sync::mpsc::Receiver<Feed>,
) {
    for f in feed {
        match f {
            Feed::Data(d) => {
                if let Err(e) = writer.write_all(&d).and_then(|()| writer.flush()) {
                    debug!("can't write to the terminal: {e}");
                    break;
                }
            }
            Feed::Resize(size) => {
                if let Err(e) = control.resize(size) {
                    debug!("can't resize the terminal: {e}");
                }
            }
        }
    }
}

/// 等程序退出的线程：退出之后最多等 [`DRAIN`] 把剩下的输出读完
fn wait_exit(term: Arc<Term>, host: Weak<TermHost>) {
    let code = term.control.wait();
    let mut s = term.lock();
    s.exit = Some(code);
    let deadline = std::time::Instant::now() + DRAIN;
    while !s.eof && !s.killed {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        s = term
            .cond
            .wait_timeout(s, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    s.done = true;
    let detached = s.attached.is_none();
    drop(s);
    term.changed();
    // 没连着时没有 pump 负责回收。
    if detached {
        // Unix 上可能还有后台进程拿着伪终端。通知读端不用再等。
        term.kill(None);
        if let Some(host) = host.upgrade() {
            host.remove(&term);
        }
    }
}

/// 本机的终端列表。不把接回凭证、公钥或输出放进全局状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalTerm {
    pub number: u32,
    pub relay: String,
    pub name: String,
    pub attached: bool,
}

/// 本机观察者单独的读取位置，不会移动远端的发送窗口。
pub struct LocalOutput {
    pub size: TermSize,
    pub offset: u64,
    pub data: Vec<u8>,
    pub more: bool,
}

/// 登记终端和撤销授权用同一把锁。每个中转只登记当前这一代，移除后即使重新加入同名中转，
/// 旧会话（包括正在开伪终端的）拿着的 `Arc` 也不再有效。
#[derive(Default)]
struct Registry {
    terms: HashMap<TermToken, Arc<Term>>,
    epochs: HashSet<Arc<str>>,
}

impl Registry {
    fn epoch(&mut self, server: &str) -> Arc<str> {
        // 没有会话、也没有断线后留着的终端，就不再记着这个中转。
        self.epochs.retain(|e| Arc::strong_count(e) > 1);
        if let Some(epoch) = self.epochs.get(server) {
            return epoch.clone();
        }
        let epoch: Arc<str> = server.into();
        self.epochs.insert(epoch.clone());
        epoch
    }

    fn current(&self, relay: &Arc<str>) -> bool {
        self.epochs
            .get(relay)
            .is_some_and(|e| Arc::ptr_eq(e, relay))
    }

    fn check_spawn(&self, relay: &Arc<str>) -> Result<(), SpawnError> {
        if !self.current(relay) {
            return Err(SpawnError::new(TermError::Unavailable));
        }
        if self.terms.len() >= MAX_HOST_TERMINALS {
            return Err(SpawnError::new(TermError::TooMany));
        }
        Ok(())
    }
}

/// 会话在等待阻塞任务时可能被取消。即使没人接收任务的结果，也要结束刚开好、还没登记的终端。
struct PendingTerm(Option<Arc<Term>>);

impl Drop for PendingTerm {
    fn drop(&mut self) {
        if let Some(term) = &self.0 {
            term.kill(None);
        }
    }
}

/// 被控端所有的终端（见模块说明）
pub struct TermHost {
    shells: Arc<dyn Shells>,
    registry: Mutex<Registry>,
    next: AtomicU32,
    changed: watch::Sender<()>,
}

impl TermHost {
    pub fn new(shells: Arc<dyn Shells>) -> Arc<Self> {
        Arc::new(Self {
            shells,
            registry: Mutex::default(),
            next: AtomicU32::new(1),
            changed: watch::Sender::new(()),
        })
    }

    fn registry(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 结束一个中转的全部终端（包括断线后留着的），同时使该中转的旧会话失效。
    pub fn kill_relay(&self, server: &str) {
        self.kill_matching(Some(server));
    }

    /// 结束所有中转的全部终端（例如本机用户关掉了远程终端）。
    pub fn kill_all(&self) {
        self.kill_matching(None);
    }

    fn kill_matching(&self, server: Option<&str>) {
        let matches = |relay: &str| server.is_none_or(|s| s == relay);
        let all: Vec<_> = {
            let mut registry = self.registry();
            registry.epochs.retain(|e| !matches(e));
            registry
                .terms
                .extract_if(|_, t| matches(&t.owner.relay))
                .map(|(_, t)| t)
                .collect()
        };
        if !all.is_empty() {
            info!(terminals = all.len(), "ending remote terminals");
            self.changed.send_replace(());
        }
        for t in all {
            t.kill(None);
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    pub fn list(&self) -> Vec<LocalTerm> {
        let mut list: Vec<_> = self
            .registry()
            .terms
            .values()
            .map(|t| LocalTerm {
                number: t.number,
                relay: t.owner.relay.to_string(),
                name: t.name.clone(),
                attached: t.lock().attached.is_some(),
            })
            .collect();
        list.sort_unstable_by_key(|t| t.number);
        list
    }

    fn local(&self, number: u32) -> Option<Arc<Term>> {
        self.registry()
            .terms
            .values()
            .find(|t| t.number == number)
            .cloned()
    }

    pub fn read(&self, number: u32, offset: u64) -> Option<LocalOutput> {
        let term = self.local(number)?;
        let s = term.lock();
        if s.killed {
            return None;
        }
        let offset = offset.clamp(s.start, s.end());
        let from = (offset - s.start) as usize;
        let to = (from + CHUNK).min(s.buf.len());
        Some(LocalOutput {
            size: s.size,
            offset,
            data: s.buf.range(from..to).copied().collect(),
            more: to < s.buf.len(),
        })
    }

    pub fn terminate(&self, number: u32) {
        if let Some(t) = self.local(number) {
            t.kill(None);
            self.remove(&t);
        }
    }

    /// 现在有几个终端（开着的、断线后留着的）
    pub fn count(&self) -> usize {
        self.registry().terms.len()
    }

    /// 只有一个中转的平台可以使用默认命名空间。
    pub fn session(
        self: &Arc<Self>,
        controller: PublicKey,
        session: u64,
        out: Outbox,
    ) -> SessionTerms {
        self.session_on("", controller, session, out)
    }

    /// `server` 上一个终端会话的终端：控制端是 `controller`，消息发到 `out`。
    pub fn session_on(
        self: &Arc<Self>,
        server: &str,
        controller: PublicKey,
        session: u64,
        out: Outbox,
    ) -> SessionTerms {
        SessionTerms {
            host: self.clone(),
            owner: Owner {
                relay: self.registry().epoch(server),
                controller,
            },
            name: String::new(),
            session,
            out,
            open: HashMap::new(),
        }
    }

    fn remove(&self, t: &Term) {
        let terms = &mut self.registry().terms;
        if terms.get(&t.token).is_some_and(|x| std::ptr::eq(&**x, t)) {
            terms.remove(&t.token);
            self.changed.send_replace(());
        }
    }

    /// 开一个新终端（三个线程都起来了），登记好
    async fn spawn(
        self: &Arc<Self>,
        session: &SessionTerms,
        a: Attach,
        size: TermSize,
    ) -> Result<Arc<Term>, SpawnError> {
        let host = self.clone();
        let owner = session.owner.clone();
        let name = session.name.clone();
        let mut task = OwnedTask(tokio::task::spawn_blocking(move || {
            host.start(owner, name, a, size)
        }));
        let mut pending = (&mut task.0).await.map_err(SpawnError::failed)??;
        // 开伪终端期间可能有别的会话占满名额，或者本机用户撤销了授权。
        let mut registry = self.registry();
        registry.check_spawn(&session.owner.relay)?;
        let term = pending.0.take().unwrap();
        registry.terms.insert(term.token, term.clone());
        Ok(term)
    }

    fn start(
        self: &Arc<Self>,
        owner: Owner,
        name: String,
        a: Attach,
        size: TermSize,
    ) -> Result<PendingTerm, SpawnError> {
        self.registry().check_spawn(&owner.relay)?;
        let pty = self.shells.spawn(size)?;
        let (feed, feed_rx) = std::sync::mpsc::sync_channel(FEED_QUEUE);
        let term = Arc::new(Term {
            token: rand::random(),
            number: self.next.fetch_add(1, Ordering::Relaxed),
            owner,
            name,
            control: pty.control.clone(),
            feed,
            state: Mutex::new(State {
                size,
                attached: Some(a),
                ..Default::default()
            }),
            cond: Condvar::new(),
            wake: Notify::new(),
        });
        let started = (|| {
            let t = term.clone();
            let reader = pty.reader;
            std::thread::Builder::new()
                .name("terminal-out".into())
                .spawn(move || read_output(t, reader))?;
            let (control, writer) = (pty.control.clone(), pty.writer);
            std::thread::Builder::new()
                .name("terminal-in".into())
                .spawn(move || write_input(control, writer, feed_rx))?;
            let t = term.clone();
            let host = Arc::downgrade(self);
            std::thread::Builder::new()
                .name("terminal-wait".into())
                .spawn(move || wait_exit(t, host))?;
            std::io::Result::Ok(())
        })();
        if let Err(e) = started {
            term.kill(None);
            return Err(SpawnError::failed(format!(
                "can't start the terminal's threads: {e}"
            )));
        }
        Ok(PendingTerm(Some(term)))
    }

    /// 只有同一中转上的同一控制端可以凭 token 接回终端。
    fn find(&self, token: &TermToken, owner: &Owner) -> Option<Arc<Term>> {
        self.registry()
            .terms
            .get(token)
            .filter(|t| t.owned_by(owner))
            .cloned()
    }

    fn available(&self, owner: &Owner) -> Vec<AvailableTerm> {
        let mut list: Vec<_> = self
            .registry()
            .terms
            .values()
            .filter(|t| t.owned_by(owner))
            .filter_map(|t| {
                let s = t.lock();
                (s.attached.is_none() && !s.killed && !s.done).then_some(AvailableTerm {
                    number: t.number,
                    token: t.token,
                })
            })
            .collect();
        list.sort_unstable_by_key(|t| t.number);
        list
    }
}

impl Drop for TermHost {
    fn drop(&mut self) {
        self.kill_all();
    }
}

/// 不是终端会话（或者这个被控端开不了终端）时回答控制端的请求：要开的告诉它开不了，别的不理
pub fn unavailable(out: &Outbox, req: &TermRequest) {
    if let TermRequest::Open { id, .. } = *req {
        let _ = out.send(&HostMsg::Terminal(Some(TermEvent::Failed {
            id,
            error: TermError::Unavailable,
            detail: None,
        })));
    }
}

/// 一个终端会话开的终端（见模块说明）
pub struct SessionTerms {
    host: Arc<TermHost>,
    owner: Owner,
    name: String,
    session: u64,
    out: Outbox,
    /// 控制端分配的编号 → 终端、往控制端发它的输出的任务
    open: HashMap<u32, (Arc<Term>, OwnedTask<()>)>,
}

impl SessionTerms {
    /// 只有完成端到端握手的终端会话才能发现自己的终端。
    pub(super) fn confirmed(&mut self, name: &str) {
        self.name = name.to_owned();
        self.send(TermEvent::Available {
            terminals: self.host.available(&self.owner),
        });
    }

    /// 执行控制端的请求
    pub async fn handle(&mut self, req: TermRequest) {
        // 已报告退出或已被其他会话接走的终端不再占用名额
        // 发送出错也会结束任务，但仍归本会话的终端必须留到 detach_all 解除流量限制。
        self.open.retain(|&id, (term, task)| {
            !task.is_finished()
                || term.lock().attached_to(Attach {
                    session: self.session,
                    id,
                })
        });
        match req {
            TermRequest::Open { id, size, resume } => self.open_term(id, size, resume).await,
            TermRequest::Input { id, data } => {
                if let Some((t, _)) = self.open.get(&id) {
                    let s = t.lock();
                    if s.attached_to(self.attach(id))
                        && let Err(std::sync::mpsc::TrySendError::Full(_)) =
                            t.feed.try_send(Feed::Data(data))
                    {
                        warn!(id, "the terminal isn't reading its input, dropped some");
                    }
                }
            }
            TermRequest::Resize { id, size } => {
                if let Some((t, _)) = self.open.get(&id) {
                    let mut s = t.lock();
                    let size = size.sanitized();
                    if s.attached_to(self.attach(id)) && t.feed.try_send(Feed::Resize(size)).is_ok()
                    {
                        s.size = size;
                    }
                }
            }
            TermRequest::Ack { id, offset } => {
                if let Some((t, _)) = self.open.get(&id) {
                    let a = self.attach(id);
                    let mut s = t.lock();
                    if s.attached_to(a) {
                        // 不能确认还没发的
                        s.acked = s.acked.max(offset.min(s.sent));
                        s.high_water = s.high_water.max(s.acked);
                        s.trim();
                    }
                    drop(s);
                    t.changed();
                }
            }
            TermRequest::Close { id } => {
                if let Some((t, task)) = self.open.remove(&id) {
                    drop(task);
                    info!(
                        session_id = self.session,
                        id, "the controller closed a remote terminal"
                    );
                    if t.kill(Some(self.attach(id))) {
                        self.host.remove(&t);
                    }
                }
            }
            TermRequest::DetachAll => self.detach_all(),
        }
    }

    fn attach(&self, id: u32) -> Attach {
        Attach {
            session: self.session,
            id,
        }
    }

    fn send(&self, e: TermEvent) {
        let _ = self.out.send(&HostMsg::Terminal(Some(e)));
    }

    fn fail(&self, id: u32, e: SpawnError) {
        warn!(id, error = ?e.error, detail = ?e.detail, "can't open a remote terminal");
        self.send(TermEvent::Failed {
            id,
            error: e.error,
            detail: e.detail,
        });
    }

    async fn open_term(&mut self, id: u32, size: TermSize, resume: Option<Resume>) {
        if !self.host.registry().current(&self.owner.relay) {
            return self.fail(id, SpawnError::new(TermError::Unavailable));
        }
        if self.open.contains_key(&id) {
            return self.fail(
                id,
                SpawnError {
                    error: TermError::Unavailable,
                    detail: Some(format!("terminal {id} is already open")),
                },
            );
        }
        if self.open.len() >= MAX_TERMINALS {
            return self.fail(id, SpawnError::new(TermError::TooMany));
        }
        let a = self.attach(id);
        let size = size.sanitized();
        let (term, want) = match resume {
            Some(r) => match self.host.find(&r.token, &self.owner) {
                Some(t) => (t, Some(r.offset)),
                None => return self.fail(id, SpawnError::new(TermError::Expired)),
            },
            None => match self.host.spawn(self, a, size).await {
                Ok(t) => (t, None),
                Err(e) => return self.fail(id, e),
            },
        };
        let (offset, replay) = {
            let mut s = term.lock();
            if s.killed || (s.done && s.attached.is_none()) {
                drop(s);
                return self.fail(id, SpawnError::new(TermError::Expired));
            }
            // 接回来：从控制端收到的地方接着发（太早的已经丢了，从还留着的最早的开始；比读到的还晚的不对，从头）
            let from = match want {
                Some(w) if w <= s.end() => w.max(s.start),
                _ => s.start,
            };
            s.acked = from;
            s.sent = from;
            s.attached = Some(a);
            if want.is_some() && term.feed.try_send(Feed::Resize(size)).is_ok() {
                s.size = size;
            }
            (from, s.high_water)
        };
        term.changed();
        self.host.changed.send_replace(());
        if want.is_some() {
            // 接回来的终端可能还连在断掉之前的会话上（它还没发现断了）：从那边拿过来，大小按这边的
            info!(
                session_id = self.session,
                id, offset, "a remote terminal was resumed"
            );
        } else {
            info!(session_id = self.session, id, "opened a remote terminal");
        }
        self.send(TermEvent::Opened {
            id,
            token: term.token,
            offset,
            number: term.number,
            replay,
        });
        let task = OwnedTask(tokio::spawn(pump(
            term.clone(),
            self.host.clone(),
            self.out.clone(),
            a,
        )));
        self.open.insert(id, (term, task));
    }

    /// 先停下发输出的任务，随即解除读线程的流量限制。正常断开和失联的处理相同。
    fn detach_all(&mut self) {
        for (id, (term, task)) in self.open.drain() {
            drop(task);
            let a = Attach {
                session: self.session,
                id,
            };
            let mut s = term.lock();
            // 已经被新的会话接走了：不关这边的事
            if !s.attached_to(a) {
                continue;
            }
            s.attached = None;
            s.trim();
            let done = s.done;
            drop(s);
            term.changed();
            if done {
                term.kill(None);
                self.host.remove(&term);
            } else {
                self.host.changed.send_replace(());
                info!(
                    session_id = self.session,
                    id, "keeping a remote terminal for the controller to resume"
                );
            }
        }
    }
}

impl Drop for SessionTerms {
    fn drop(&mut self) {
        self.detach_all();
    }
}

/// 把终端 `term` 的输出按窗口发给控制端（连在 `a` 上的时候），发完了、程序退出了就告诉控制端
async fn pump(term: Arc<Term>, host: Arc<TermHost>, out: Outbox, a: Attach) {
    loop {
        let woken = term.wake.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        enum Step {
            Send(Vec<u8>, u64),
            Exit(Option<i32>),
            Wait,
        }
        let step = {
            let s = term.lock();
            let end = s.end();
            let room = (s.acked + WINDOW).saturating_sub(s.sent);
            if !s.attached_to(a) {
                // 本机结束了它，或者另一个会话接走了它
                Step::Exit(None)
            } else if s.sent < end && room > 0 {
                let from = (s.sent - s.start) as usize;
                // 旧屏幕处理过的输出和新输出分开发，重放终端查询时不要影响新查询。
                let until = if s.sent < s.high_water {
                    s.high_water
                } else {
                    end
                };
                let n = ((until - s.sent).min(room) as usize).min(CHUNK);
                let data: Vec<u8> = s.buf.range(from..from + n).copied().collect();
                Step::Send(data, s.sent)
            } else if s.done && s.sent == end {
                Step::Exit(s.exit.flatten())
            } else {
                Step::Wait
            }
        };
        match step {
            Step::Send(data, at) => {
                let n = data.len() as u64;
                match out.send(&HostMsg::Terminal(Some(TermEvent::Output {
                    id: a.id,
                    data,
                }))) {
                    Ok(()) => {
                        let mut s = term.lock();
                        if s.attached_to(a) && s.sent == at {
                            s.sent += n;
                        }
                        drop(s);
                        // 读线程可能在等发出去
                        term.cond.notify_all();
                    }
                    Err(SendError::Full) => tokio::time::sleep(FULL_RETRY).await,
                    Err(e) => {
                        debug!(id = a.id, "stopped sending a terminal's output: {e}");
                        return;
                    }
                }
            }
            Step::Exit(code) => {
                info!(id = a.id, ?code, "a remote terminal exited");
                let _ = out.send(&HostMsg::Terminal(Some(TermEvent::Exited {
                    id: a.id,
                    code,
                })));
                if term.kill(Some(a)) {
                    host.remove(&term);
                }
                return;
            }
            Step::Wait => woken.await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::queue::{self, LaneReceiver};
    use airhand_proto::framing;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// 假的伪终端：写进去的原样回显（像打开了回显的终端），关掉 / 结束时读到结尾
    struct Echo {
        exited: Mutex<Option<Option<i32>>>,
        cond: Condvar,
        sizes: Mutex<Vec<TermSize>>,
        killed: AtomicBool,
    }

    impl Echo {
        fn exit(&self, code: Option<i32>) {
            *self.exited.lock().unwrap() = Some(code);
            self.cond.notify_all();
        }
    }

    impl PtyControl for Echo {
        fn resize(&self, size: TermSize) -> std::io::Result<()> {
            self.sizes.lock().unwrap().push(size);
            Ok(())
        }
        fn wait(&self) -> Option<i32> {
            let mut e = self.exited.lock().unwrap();
            loop {
                if let Some(c) = *e {
                    return c;
                }
                e = self.cond.wait(e).unwrap();
            }
        }
        fn kill(&self) {
            self.killed.store(true, Ordering::SeqCst);
            self.exit(None);
        }
    }

    /// 管道：写端写进去的，读端读出来；程序退出了读端读到结尾
    struct Pipe {
        data: Mutex<(VecDeque<u8>, bool)>,
        cond: Condvar,
    }

    struct PipeReader(Arc<Pipe>);
    impl Read for PipeReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let mut d = self.0.data.lock().unwrap();
            loop {
                if !d.0.is_empty() {
                    let n = buf.len().min(d.0.len());
                    for (i, b) in d.0.drain(..n).enumerate() {
                        buf[i] = b;
                    }
                    return Ok(n);
                }
                if d.1 {
                    return Ok(0);
                }
                d = self.0.cond.wait(d).unwrap();
            }
        }
    }

    struct PipeWriter(Arc<Pipe>);
    impl Write for PipeWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.data.lock().unwrap().0.extend(buf);
            self.0.cond.notify_all();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    type PausedSpawn = (Arc<Echo>, tokio::sync::oneshot::Sender<()>);

    #[derive(Default)]
    struct Fakes {
        spawned: AtomicUsize,
        last: Mutex<Option<(Arc<Echo>, Arc<Pipe>)>>,
        pause: Option<tokio::sync::mpsc::UnboundedSender<PausedSpawn>>,
    }

    impl Shells for Fakes {
        fn spawn(&self, size: TermSize) -> Result<Pty, SpawnError> {
            self.spawned.fetch_add(1, Ordering::SeqCst);
            let echo = Arc::new(Echo {
                exited: Mutex::default(),
                cond: Condvar::new(),
                sizes: Mutex::new(vec![size]),
                killed: AtomicBool::new(false),
            });
            let pipe = Arc::new(Pipe {
                data: Mutex::default(),
                cond: Condvar::new(),
            });
            *self.last.lock().unwrap() = Some((echo.clone(), pipe.clone()));
            // 程序退出了：读端读到结尾
            let (e, p) = (echo.clone(), pipe.clone());
            std::thread::spawn(move || {
                e.wait();
                p.data.lock().unwrap().1 = true;
                p.cond.notify_all();
            });
            if let Some(pause) = &self.pause {
                let (resume, wait) = tokio::sync::oneshot::channel();
                pause.send((echo.clone(), resume)).unwrap();
                let _ = wait.blocking_recv();
            }
            Ok(Pty {
                reader: Box::new(PipeReader(pipe.clone())),
                writer: Box::new(PipeWriter(pipe)),
                control: echo,
            })
        }
    }

    impl Fakes {
        fn last(&self) -> (Arc<Echo>, Arc<Pipe>) {
            self.last.lock().unwrap().clone().unwrap()
        }
    }

    const KEY: PublicKey = [5; 32];

    fn events(rx: &mut LaneReceiver) -> Vec<TermEvent> {
        std::iter::from_fn(|| rx.try_recv())
            .filter_map(
                |b| match framing::decode_known(&b[framing::PREFIX..]).unwrap() {
                    HostMsg::Terminal(Some(e)) => Some(e),
                    _ => None,
                },
            )
            .collect()
    }

    /// 等到收到满足 `f` 的事件，返回之前收到的全部
    async fn until(rx: &mut LaneReceiver, f: impl Fn(&TermEvent) -> bool) -> Vec<TermEvent> {
        let mut all = Vec::new();
        for _ in 0..500 {
            all.extend(events(rx));
            if all.iter().any(&f) {
                return all;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("didn't get the event: {all:?}");
    }

    fn output(events: &[TermEvent]) -> Vec<u8> {
        events
            .iter()
            .flat_map(|e| match e {
                TermEvent::Output { data, .. } => data.clone(),
                _ => Vec::new(),
            })
            .collect()
    }

    fn open(id: u32) -> TermRequest {
        TermRequest::Open {
            id,
            size: TermSize {
                cols: 100,
                rows: 30,
            },
            resume: None,
        }
    }

    fn relay_session(host: &Arc<TermHost>, server: &str, id: u64) -> (SessionTerms, LaneReceiver) {
        let (out, rx, _) = queue::channel();
        (host.session_on(server, KEY, id, out), rx)
    }

    fn discover(terms: &mut SessionTerms, rx: &mut LaneReceiver) -> Vec<AvailableTerm> {
        terms.confirmed("laptop");
        match events(rx).as_slice() {
            [TermEvent::Available { terminals }] => terminals.clone(),
            got => panic!("expected a list of terminals: {got:?}"),
        }
    }

    fn opened(rx: &mut LaneReceiver) -> AvailableTerm {
        let got = events(rx);
        let [TermEvent::Opened { number, token, .. }] = got[..] else {
            panic!("expected one open terminal: {got:?}");
        };
        AvailableTerm { number, token }
    }

    fn failed(rx: &mut LaneReceiver, id: u32, error: TermError) {
        let got = events(rx);
        assert!(
            got.contains(&TermEvent::Failed {
                id,
                error,
                detail: None
            }),
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn the_same_controller_on_two_relays_cannot_discover_or_take_over_across_relays() {
        let fakes = Arc::new(Fakes::default());
        let host = TermHost::new(fakes.clone());
        let resume = |token| TermRequest::Open {
            id: 1,
            size: TermSize::default(),
            resume: Some(Resume { token, offset: 0 }),
        };
        // 两个中转恰巧分配了相同的会话编号，控制端也用了相同的终端编号。
        let (mut a, mut rx_a) = relay_session(&host, "a", 7);
        let (mut b, mut rx_b) = relay_session(&host, "b", 7);
        assert!(discover(&mut a, &mut rx_a).is_empty());
        a.handle(open(1)).await;
        let first = opened(&mut rx_a);
        drop(a);

        assert!(discover(&mut b, &mut rx_b).is_empty());
        b.handle(resume(first.token)).await;
        failed(&mut rx_b, 1, TermError::Expired);
        b.handle(open(1)).await;
        let second = opened(&mut rx_b);
        assert_ne!(first.number, second.number);

        let (mut again, mut rx) = relay_session(&host, "a", 8);
        assert_eq!(discover(&mut again, &mut rx), std::slice::from_ref(&first));
        // 即使拿到了凭证，也不能抢走另一个中转上还连着的终端。
        again.handle(resume(second.token)).await;
        failed(&mut rx, 1, TermError::Expired);
        drop(b);
        again.handle(resume(first.token)).await;
        assert_eq!(opened(&mut rx), first);
        assert_eq!(fakes.spawned.load(Ordering::SeqCst), 2);

        let list = host.list();
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].relay.as_str(), list[0].attached), ("a", true));
        assert_eq!((list[1].relay.as_str(), list[1].attached), ("b", false));
        host.terminate(second.number);
        assert!(host.read(second.number, 0).is_none());
        assert!(host.read(first.number, 0).is_some());
        host.kill_all();
    }

    #[tokio::test]
    async fn killing_one_relay_revokes_its_sessions_and_attached_and_detached_terminals() {
        let fakes = Arc::new(Fakes::default());
        let host = TermHost::new(fakes.clone());
        let (mut a, _) = relay_session(&host, "a", 1);
        let (mut late, mut rx_late) = relay_session(&host, "a", 2);
        let (mut b, mut rx_b) = relay_session(&host, "b", 1);
        a.handle(open(1)).await;
        let (detached, _) = fakes.last();
        a.handle(TermRequest::DetachAll).await;
        a.handle(open(2)).await;
        let (attached, _) = fakes.last();
        b.handle(open(1)).await;
        let (other, _) = fakes.last();
        let kept = opened(&mut rx_b);
        assert_eq!(host.count(), 3);

        let changed = host.subscribe();
        host.kill_relay("a");
        assert!(changed.has_changed().unwrap());
        assert!(detached.killed.load(Ordering::SeqCst));
        assert!(attached.killed.load(Ordering::SeqCst));
        assert!(!other.killed.load(Ordering::SeqCst));
        assert_eq!(host.count(), 1);
        assert_eq!(host.list()[0].number, kept.number);
        b.handle(TermRequest::Input {
            id: 1,
            data: b"live".to_vec(),
        })
        .await;
        let got = until(&mut rx_b, |e| matches!(e, TermEvent::Output { .. })).await;
        assert_eq!(output(&got), b"live");
        assert_eq!(host.read(kept.number, 0).unwrap().data, b"live");
        b.handle(open(2)).await;
        opened(&mut rx_b);

        // 重新加入同名中转后，旧会话才完成确认：看不到新一代的终端，也开不了新的。
        let (mut fresh, mut rx) = relay_session(&host, "a", 3);
        fresh.handle(open(1)).await;
        opened(&mut rx);
        fresh.handle(TermRequest::DetachAll).await;
        assert!(discover(&mut late, &mut rx_late).is_empty());
        late.handle(open(1)).await;
        failed(&mut rx_late, 1, TermError::Unavailable);

        host.kill_all();
        assert_eq!(host.count(), 0);
        assert!(other.killed.load(Ordering::SeqCst));
        fresh.handle(open(2)).await;
        failed(&mut rx, 2, TermError::Unavailable);
        b.handle(open(3)).await;
        failed(&mut rx_b, 3, TermError::Unavailable);
        assert_eq!(fakes.spawned.load(Ordering::SeqCst), 5);
    }

    #[tokio::test]
    async fn relay_revocation_fences_blocking_spawns_even_when_the_session_is_cancelled() {
        let (pause, mut paused) = tokio::sync::mpsc::unbounded_channel();
        let host = TermHost::new(Arc::new(Fakes {
            pause: Some(pause),
            ..Default::default()
        }));
        let start = |relay, id| {
            let (mut terms, rx) = relay_session(&host, relay, id);
            (tokio::spawn(async move { terms.handle(open(1)).await }), rx)
        };
        let mut next = async || {
            tokio::time::timeout(Duration::from_secs(5), paused.recv())
                .await
                .unwrap()
                .unwrap()
        };
        let (a, mut rx_a) = start("a", 1);
        let (revoked, finish_a) = next().await;
        let (b, mut rx_b) = start("b", 1);
        let (other, finish_b) = next().await;
        let (aborted, _) = start("a", 2);
        let (cancelled, finish_cancelled) = next().await;

        assert_eq!(host.count(), 0);
        host.kill_relay("a");
        let _replacement = relay_session(&host, "a", 3);
        aborted.abort();
        assert!(aborted.await.unwrap_err().is_cancelled());
        finish_cancelled.send(()).unwrap();
        finish_a.send(()).unwrap();
        finish_b.send(()).unwrap();
        a.await.unwrap();
        b.await.unwrap();
        failed(&mut rx_a, 1, TermError::Unavailable);
        assert!(revoked.killed.load(Ordering::SeqCst));
        assert!(!other.killed.load(Ordering::SeqCst));
        assert_eq!(host.count(), 1);
        assert_eq!(host.list()[0].number, opened(&mut rx_b).number);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !cancelled.killed.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        host.kill_all();
    }

    #[test]
    fn unused_relay_epochs_do_not_accumulate() {
        let host = TermHost::new(Arc::new(Fakes::default()));
        for id in 0..100 {
            drop(relay_session(&host, &id.to_string(), id));
        }
        assert!(host.registry().epochs.len() <= 1);
    }

    #[tokio::test]
    async fn input_echoes_and_exit_is_reported_after_the_output() {
        let fakes = Arc::new(Fakes::default());
        let host = TermHost::new(fakes.clone());
        let (out, mut rx, _bulk) = queue::channel();
        let mut terms = host.session(KEY, 1, out);
        terms.handle(open(1)).await;
        let got = until(&mut rx, |e| matches!(e, TermEvent::Opened { .. })).await;
        assert!(matches!(
            got[..],
            [TermEvent::Opened {
                id: 1,
                offset: 0,
                replay: 0,
                ..
            }]
        ));
        terms
            .handle(TermRequest::Input {
                id: 1,
                data: b"hello".to_vec(),
            })
            .await;
        terms
            .handle(TermRequest::Resize {
                id: 1,
                size: TermSize { cols: 0, rows: 9 },
            })
            .await;
        let got = until(&mut rx, |e| matches!(e, TermEvent::Output { .. })).await;
        assert_eq!(output(&got), b"hello");
        let (echo, _) = fakes.last();
        echo.exit(Some(3));
        let got = until(&mut rx, |e| matches!(e, TermEvent::Exited { .. })).await;
        assert!(matches!(
            got[..],
            [TermEvent::Exited {
                id: 1,
                code: Some(3)
            }]
        ));
        assert_eq!(
            *echo.sizes.lock().unwrap(),
            [
                TermSize {
                    cols: 100,
                    rows: 30
                },
                TermSize { cols: 1, rows: 9 }
            ]
        );
        // 退出了的不再算数：同一个编号可以再开
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(host.count(), 0);
        terms.handle(open(1)).await;
        until(&mut rx, |e| matches!(e, TermEvent::Opened { .. })).await;
        terms.handle(TermRequest::Close { id: 1 }).await;
        assert!(fakes.last().0.killed.load(Ordering::SeqCst));
        assert_eq!(host.count(), 0);
    }

    /// 发出去、没确认的不超过窗口；确认了接着发
    #[tokio::test]
    async fn output_waits_for_acknowledgements() {
        let fakes = Arc::new(Fakes::default());
        let host = TermHost::new(fakes.clone());
        let (out, mut rx, _bulk) = queue::channel();
        let mut terms = host.session(KEY, 1, out);
        terms.handle(open(1)).await;
        let total = 3 * WINDOW as usize;
        let (_, pipe) = fakes.last();
        pipe.data
            .lock()
            .unwrap()
            .0
            .extend(std::iter::repeat_n(7u8, total));
        pipe.cond.notify_all();
        let mut got = 0usize;
        let mut acked = 0u64;
        let mut idle = 0;
        for _ in 0..5000 {
            let n = output(&events(&mut rx)).len();
            got += n;
            assert!(
                got as u64 - acked <= WINDOW,
                "{got} sent, {acked} acknowledged"
            );
            if got == total {
                break;
            }
            if n > 0 {
                idle = 0;
                continue;
            }
            // 好一会儿什么也不发了：窗口满了，确认一下
            idle += 1;
            if idle >= 3 && got as u64 > acked {
                acked = got as u64;
                terms
                    .handle(TermRequest::Ack {
                        id: 1,
                        offset: acked,
                    })
                    .await;
                idle = 0;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert_eq!(got, total);
        terms.handle(TermRequest::Close { id: 1 }).await;
    }

    /// 会话断掉了：终端留着，断开期间的输出也留着；同一个控制端带着凭证接回来，从它收到的地方接着发。
    /// 别的控制端接不回去；只有明确关掉终端才结束程序
    #[tokio::test]
    async fn a_dropped_session_can_be_resumed_by_the_same_controller() {
        let fakes = Arc::new(Fakes::default());
        let host = TermHost::new(fakes.clone());
        let (out, mut rx, _bulk) = queue::channel();
        let mut terms = host.session(KEY, 1, out);
        terms.handle(open(1)).await;
        let got = until(&mut rx, |e| matches!(e, TermEvent::Opened { .. })).await;
        let TermEvent::Opened { token, .. } = got[0] else {
            unreachable!()
        };
        terms
            .handle(TermRequest::Input {
                id: 1,
                data: b"abc".to_vec(),
            })
            .await;
        let got = until(&mut rx, |e| matches!(e, TermEvent::Output { .. })).await;
        assert_eq!(output(&got), b"abc");
        // 控制端只收到了 "ab"（"c" 在路上丢了），然后断了
        drop(terms);
        assert_eq!(host.count(), 1);
        let (_, pipe) = fakes.last();
        PipeWriter(pipe.clone()).write_all(b"def").unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;

        let resume = |token, offset| TermRequest::Open {
            id: 4,
            size: TermSize { cols: 50, rows: 10 },
            resume: Some(Resume { token, offset }),
        };
        // 别的控制端：接不回去
        let (out2, mut rx2, _bulk2) = queue::channel();
        let mut other = host.session([6; 32], 2, out2);
        other.handle(resume(token, 2)).await;
        let got = until(&mut rx2, |e| matches!(e, TermEvent::Failed { .. })).await;
        assert!(matches!(
            got[..],
            [TermEvent::Failed {
                id: 4,
                error: TermError::Expired,
                ..
            }]
        ));
        // 同一个控制端
        let (out3, mut rx3, _bulk3) = queue::channel();
        let mut again = host.session(KEY, 3, out3);
        again.handle(resume(token, 2)).await;
        let got = until(&mut rx3, |e| matches!(e, TermEvent::Output { .. })).await;
        assert!(matches!(
            got[0],
            TermEvent::Opened {
                id: 4,
                offset: 2,
                token: returned,
                ..
            } if returned == token
        ));
        assert_eq!(output(&got), b"cdef");
        assert_eq!(fakes.spawned.load(Ordering::SeqCst), 1);
        again.handle(TermRequest::Close { id: 4 }).await;
        assert!(fakes.last().0.killed.load(Ordering::SeqCst));
        assert_eq!(host.count(), 0);
    }

    /// 关标签再打开：即使本地已经没有凭证和屏幕，也能找回自己开过的终端，重放已确认的输出。
    #[tokio::test]
    async fn fresh_tab_discovers_and_replays_only_its_own_detached_terminal() {
        let fakes = Arc::new(Fakes::default());
        let host = TermHost::new(fakes.clone());
        let (out, mut rx, _bulk) = queue::channel();
        let mut first = host.session(KEY, 1, out);
        first.confirmed("laptop");
        first.handle(open(1)).await;
        let (echo, pipe) = fakes.last();
        PipeWriter(pipe.clone()).write_all(b"before").unwrap();
        until(&mut rx, |e| matches!(e, TermEvent::Output { .. })).await;
        first.handle(TermRequest::Ack { id: 1, offset: 6 }).await;
        let number = host.list()[0].number;
        assert!(host.available(&first.owner).is_empty());
        assert_eq!(host.read(number, 0).unwrap().data, b"before");
        first.handle(TermRequest::DetachAll).await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(3600)).await;
        tokio::time::resume();
        assert_eq!(
            host.list(),
            [LocalTerm {
                number,
                relay: String::new(),
                name: "laptop".into(),
                attached: false
            }]
        );
        assert!(!echo.killed.load(Ordering::SeqCst));
        let other = host.session([0; 32], 3, queue::channel().0);
        assert!(host.available(&other.owner).is_empty());
        PipeWriter(pipe).write_all(b" after").unwrap();
        for _ in 0..200 {
            if !host.read(number, 6).unwrap().data.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(host.read(number, 6).unwrap().data, b" after");
        let (out, mut rx, _bulk) = queue::channel();
        let mut next = host.session(KEY, 2, out);
        next.confirmed("laptop");
        let TermEvent::Available { terminals } = events(&mut rx).pop().unwrap() else {
            panic!()
        };
        assert_eq!(terminals.len(), 1);
        assert_eq!(terminals[0].number, number);
        next.handle(TermRequest::Open {
            id: 2,
            size: TermSize::default(),
            resume: Some(Resume {
                token: terminals[0].token,
                offset: 0,
            }),
        })
        .await;
        let got = until(&mut rx, |e| matches!(e, TermEvent::Output { .. })).await;
        assert!(matches!(
            got[0],
            TermEvent::Opened {
                offset: 0,
                replay: 6,
                token,
                ..
            } if token == terminals[0].token
        ));
        assert_eq!(output(&got), b"before after");
        assert_eq!(fakes.spawned.load(Ordering::SeqCst), 1);
        assert!(host.list()[0].attached);
        host.terminate(number);
        until(&mut rx, |e| matches!(e, TermEvent::Exited { id: 2, .. })).await;
        assert!(echo.killed.load(Ordering::SeqCst));
        assert!(host.read(number, 0).is_none());
    }

    #[tokio::test]
    async fn takeover_fences_old_requests_and_detached_exit_releases_the_slot() {
        let fakes = Arc::new(Fakes::default());
        let host = TermHost::new(fakes.clone());
        let (out, mut rx, _bulk) = queue::channel();
        let mut old = host.session(KEY, 1, out);
        old.handle(open(1)).await;
        let TermEvent::Opened { token, .. } = events(&mut rx)[0] else {
            panic!()
        };
        let (out, mut rx, _bulk) = queue::channel();
        let mut next = host.session(KEY, 2, out);
        next.handle(TermRequest::Open {
            id: 2,
            size: TermSize::default(),
            resume: Some(Resume { token, offset: 0 }),
        })
        .await;
        old.handle(TermRequest::Input {
            id: 1,
            data: b"stale".to_vec(),
        })
        .await;
        old.handle(TermRequest::Close { id: 1 }).await;
        drop(old);
        next.handle(TermRequest::Input {
            id: 2,
            data: b"live".to_vec(),
        })
        .await;
        assert_eq!(
            output(&until(&mut rx, |e| matches!(e, TermEvent::Output { .. })).await),
            b"live"
        );
        drop(next);
        fakes.last().0.exit(Some(0));
        for _ in 0..200 {
            if host.count() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(host.count(), 0);
    }

    /// 断开期间输出太多：只留最近的 KEEP 字节，接回来时从留着的最早的地方开始（比要的晚：中间丢了）
    #[tokio::test]
    async fn a_long_absence_keeps_only_the_latest_output() {
        let fakes = Arc::new(Fakes::default());
        let host = TermHost::new(fakes.clone());
        let (out, mut rx, _bulk) = queue::channel();
        let mut terms = host.session(KEY, 1, out);
        terms.handle(open(1)).await;
        let got = until(&mut rx, |e| matches!(e, TermEvent::Opened { .. })).await;
        let TermEvent::Opened { token, .. } = got[0] else {
            unreachable!()
        };
        drop(terms);
        let (_, pipe) = fakes.last();
        let total = KEEP + 1000;
        PipeWriter(pipe.clone())
            .write_all(&vec![1u8; total])
            .unwrap();
        for _ in 0..200 {
            if pipe.data.lock().unwrap().0.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (out, mut rx, _bulk) = queue::channel();
        let mut again = host.session(KEY, 2, out);
        let local = host.read(host.list()[0].number, 0).unwrap();
        assert_eq!(local.offset, 1000);
        assert_eq!(local.data.len(), CHUNK);
        assert!(local.more);
        again
            .handle(TermRequest::Open {
                id: 1,
                size: TermSize::default(),
                resume: Some(Resume { token, offset: 0 }),
            })
            .await;
        let got = until(&mut rx, |e| matches!(e, TermEvent::Opened { .. })).await;
        assert!(matches!(
            got[0],
            TermEvent::Opened {
                offset: 1000,
                token: returned,
                ..
            } if returned == token
        ));
        // 踢人：断线后留着的也结束
        drop(again);
        assert_eq!(host.count(), 1);
        host.kill_all();
        assert_eq!(host.count(), 0);
        assert!(fakes.last().0.killed.load(Ordering::SeqCst));
    }

    /// 一个会话最多开 MAX_TERMINALS 个；编号重复的不开
    #[tokio::test]
    async fn limits() {
        let fakes = Arc::new(Fakes::default());
        let host = TermHost::new(fakes.clone());
        let (out, mut rx, _bulk) = queue::channel();
        let mut terms = host.session(KEY, 1, out);
        for id in 0..MAX_TERMINALS as u32 {
            terms.handle(open(id)).await;
        }
        terms.handle(open(0)).await;
        terms.handle(open(99)).await;
        let got = until(&mut rx, |e| {
            matches!(
                e,
                TermEvent::Failed {
                    id: 99,
                    error: TermError::TooMany,
                    ..
                }
            )
        })
        .await;
        assert!(got.iter().any(|e| matches!(
            e,
            TermEvent::Failed {
                id: 0,
                error: TermError::Unavailable,
                ..
            }
        )));
        assert_eq!(fakes.spawned.load(Ordering::SeqCst), MAX_TERMINALS);
        drop(terms);
        assert_eq!(host.count(), MAX_TERMINALS);
        host.kill_all();
    }
}
