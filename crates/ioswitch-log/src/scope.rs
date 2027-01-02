//! 这个线程正在做哪一次操作。做的时候记下的事件自动带上它的编号和是谁引起的，
//! 一次点击之后内部发生了什么才能从头连到尾。

use std::{cell::RefCell, marker::PhantomData};

use crate::Id;

thread_local! {
    static CURRENT: RefCell<Option<Operation>> = const { RefCell::new(None) };
}

/// 一次操作。`trigger` 是谁引起的，例如界面、命令行和后台的监视
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operation {
    pub(crate) id: Id,
    pub(crate) trigger: &'static str,
}

/// 丢弃时换回外面那一次
pub struct Entered {
    before: Option<Operation>,
    /// 只能在进入的那个线程里丢弃
    _thread: PhantomData<*const ()>,
}

impl Operation {
    pub fn new(trigger: &'static str) -> Self {
        Self {
            id: Id::random(),
            trigger,
        }
    }

    /// 已经在一次操作里就算它的一步，不然是新的一次
    pub fn join(trigger: &'static str) -> Self {
        Self::current().unwrap_or_else(|| Self::new(trigger))
    }

    pub(crate) fn current() -> Option<Self> {
        CURRENT.with_borrow(Clone::clone)
    }

    /// 从现在起到返回值丢弃，这个线程记的都算这一次的
    #[must_use]
    pub fn enter(&self) -> Entered {
        Entered {
            before: CURRENT.replace(Some(self.clone())),
            _thread: PhantomData,
        }
    }

    /// 换一个线程接着做现在这一次
    pub fn carry<T>(work: impl FnOnce() -> T) -> impl FnOnce() -> T {
        let operation = Self::current();
        move || {
            let _entered = operation.as_ref().map(Self::enter);
            work()
        }
    }
}

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(self.before.take());
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn steps_join_the_operation_around_them() {
        let now = || Operation::current().map(|it| it.trigger);
        assert_eq!(now(), None);
        let click = Operation::new("window");
        {
            let _click = click.enter();
            assert_eq!(Operation::join("background"), click);
            {
                let _other = Operation::new("background").enter();
                assert_eq!(now(), Some("background"));
            }
            assert_eq!(now(), Some("window"));
            // 普通的线程不算，接着做的才算
            assert_eq!(thread::spawn(Operation::current).join().unwrap(), None);
            let carried = thread::spawn(Operation::carry(Operation::current));
            assert_eq!(carried.join().unwrap(), Some(click.clone()));
        }
        assert_eq!(now(), None);
    }
}
