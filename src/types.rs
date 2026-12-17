//! 公共参数里取值固定的枚举。每个枚举都有 `as_str()`，返回发给服务端的原值。

macro_rules! str_enum {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $var:ident => $s:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$vdoc])* $var),+
        }

        impl $name {
            /// 发给服务端的原值。
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$var => $s),+
                }
            }

            /// 全部取值。
            pub const ALL: &'static [$name] = &[$($name::$var),+];
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl std::str::FromStr for $name {
            type Err = crate::dingtalk::DtError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                let t = s.trim();
                $name::ALL
                    .iter()
                    .copied()
                    .find(|v| v.as_str().eq_ignore_ascii_case(t))
                    .ok_or_else(|| {
                        let all: Vec<&str> = $name::ALL.iter().map(|v| v.as_str()).collect();
                        crate::dingtalk::DtError::validation(format!(
                            "{} 不支持 {t:?}，可选：{}",
                            stringify!($name),
                            all.join(" / ")
                        ))
                    })
            }
        }
    };
}

str_enum! {
    /// 监听范围（[`crate::ListenSpec::kind`]）。
    ListenKind {
        /// 你的所有单聊
        AllDirect => "all-direct",
        /// 你所在的所有群
        AllGroup => "all-group",
        /// @我的消息
        AtMe => "at-me",
        /// 某个人发来的消息
        Sender => "sender",
        /// 某个群
        Group => "group",
    }
}

str_enum! {
    /// 监听的事件类型（[`crate::ListenSpec::events`]）。
    ListenEvent {
        /// 消息
        Message => "message",
        /// 表情回应（只支持 sender / group）
        Reaction => "reaction",
        /// 已读（只支持 sender / group）
        Read => "read",
        /// 撤回（只支持 sender / group）
        Recall => "recall",
    }
}

str_enum! {
    /// 排序方向。
    SortOrder {
        Asc => "asc",
        Desc => "desc",
    }
}

str_enum! {
    /// 会话列表的排序方式（[`crate::ChatListOptions::sort`]）。
    ChatSort {
        /// 按创建时间升序
        CreateTime => "create_time",
        /// 按最近消息降序
        ActiveTime => "active_time",
    }
}

str_enum! {
    /// 会话类型。
    ConversationKind {
        /// 群聊
        Group => "group",
        /// 单聊
        P2p => "p2p",
    }
}

str_enum! {
    /// 置顶会话的本地过滤（[`crate::TopConversationsOptions::conversation_type`]）。
    ConversationFilter {
        All => "all",
        Group => "group",
        Direct => "direct",
    }
}

str_enum! {
    /// 群类型。
    GroupType {
        /// 企业内部群
        Internal => "INTERNAL",
        /// 外部群
        External => "EXTERNAL",
        /// 普通群
        Normal => "NORMAL",
    }
}

str_enum! {
    /// 群成员类型（[`crate::ChatMembersOptions::member_types`]）。
    MemberType {
        User => "user",
        Bot => "bot",
    }
}

str_enum! {
    /// 事件目录的类别（[`crate::EventListOptions::category`]）。
    EventCategory {
        Im => "im",
        Oa => "oa",
        Yida => "yida",
        Voip => "voip",
        Todo => "todo",
        Card => "card",
        Contact => "contact",
        Minutes => "minutes",
        Calendar => "calendar",
        Meeting => "meeting",
        Drive => "drive",
        Aitable => "aitable",
        AppEvent => "appEvent",
    }
}

str_enum! {
    /// 订阅状态过滤（[`crate::EventStatusOptions::status`]）。
    SubscriptionStatus {
        Active => "active",
        Paused => "paused",
        Error => "error",
        Deleted => "deleted",
        All => "all",
    }
}

str_enum! {
    /// 消息资源 ID 的类型（[`crate::DownloadResourceOptions::resource_type`]）。
    ResourceType {
        MediaId => "mediaId",
        FileId => "fileId",
        Image => "image",
        File => "file",
    }
}

str_enum! {
    /// `send_file` 的消息类型。服务端都按文件消息展示。
    FileMessageType {
        File => "file",
        Audio => "audio",
        Video => "video",
    }
}
