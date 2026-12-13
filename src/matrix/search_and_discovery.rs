use anyhow::{Context, Result, anyhow};
use matrix_sdk::{
    Client,
    room_directory_search::RoomDirectorySearch,
    ruma::{OwnedRoomId, RoomOrAliasId},
};
use matrix_sdk_ui::{
    search_service::{ResultType, SearchService},
    timeline::{MsgLikeKind, TimelineDetails, TimelineItemContent},
};

use crate::{
    bridge::{
        DirectoryRoomSnapshot, RoomPreviewSnapshot, SearchResultSnapshot, UserSearchSnapshot,
    },
    format::{collapse_single_line, format_room_timestamp_with_clock},
    matrix::spaces::format_join_rule_summary,
};

/// 基于 `matrix-sdk-ui::SearchService` 执行本地 E2EE 消息全文搜索（返回首页或分页结果）。
pub async fn run_global_message_search(
    client: &Client,
    service: &SearchService,
    query: String,
    use_24h_time: bool,
) -> Result<(Vec<SearchResultSnapshot>, bool)> {
    service
        .set_query(query)
        .await
        .map_err(|err| anyhow!("本地搜索执行失败：{err}"))?;
    Ok(collect_search_results(client, service, use_24h_time).await)
}

/// 加载全局消息搜索的下一页。
pub async fn paginate_global_message_search(
    client: &Client,
    service: &SearchService,
    use_24h_time: bool,
) -> Result<(Vec<SearchResultSnapshot>, bool)> {
    service
        .paginate()
        .await
        .map_err(|err| anyhow!("加载更多搜索结果失败：{err}"))?;
    Ok(collect_search_results(client, service, use_24h_time).await)
}

async fn collect_search_results(
    client: &Client,
    service: &SearchService,
    use_24h_time: bool,
) -> (Vec<SearchResultSnapshot>, bool) {
    let raw_items = service.results().await;
    let end_reached = matches!(
        service.pagination_state(),
        matrix_sdk_ui::search_service::PaginationState::Idle { end_reached: true }
    );

    let mut snapshots = Vec::with_capacity(raw_items.len());
    for item in raw_items {
        let ResultType::Message(msg) = item;
        let room_name = client
            .get_room(&msg.room_id)
            .and_then(|r| r.cached_display_name().map(|d| collapse_single_line(&d.to_string())))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| msg.room_id.to_string());
        let sender_name = match &msg.sender_profile {
            TimelineDetails::Ready(p) => p
                .display_name
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| msg.sender.to_string()),
            _ => msg.sender.to_string(),
        };
        let body = extract_search_body(&msg.content);
        let timestamp = format_room_timestamp_with_clock(i64::from(msg.timestamp.get()), use_24h_time);

        snapshots.push(SearchResultSnapshot {
            room_id: msg.room_id.to_string(),
            room_name,
            event_id: msg.event_id.to_string(),
            sender_name,
            body,
            timestamp,
        });
    }
    (snapshots, end_reached)
}

fn extract_search_body(content: &TimelineItemContent) -> String {
    match content {
        TimelineItemContent::MsgLike(m) => match &m.kind {
            MsgLikeKind::Message(msg) => collapse_single_line(msg.body()),
            MsgLikeKind::Sticker(s) => format!("[贴纸] {}", s.content().body),
            MsgLikeKind::Poll(_) => "[投票消息]".to_owned(),
            _ => "[消息]".to_owned(),
        },
        _ => "[动态]".to_owned(),
    }
}

/// 搜索 Homeserver 用户目录（用于发起私聊或邀请成员自动补全）。
pub async fn search_directory_users(
    client: &Client,
    query: &str,
    limit: u64,
) -> Result<Vec<UserSearchSnapshot>> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let resp = client
        .search_users(trimmed, limit)
        .await
        .context("failed to search user directory")?;
    let mut out = Vec::with_capacity(resp.results.len());
    for user in resp.results {
        let uid = user.user_id.to_string();
        let display_name = user
            .display_name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| uid.clone());
        out.push(UserSearchSnapshot {
            user_id: uid,
            display_name,
        });
    }
    Ok(out)
}

/// 搜索服务器公开房间目录。
pub async fn search_public_room_directory(
    client: &Client,
    query: &str,
) -> Result<Vec<DirectoryRoomSnapshot>> {
    let mut search = RoomDirectorySearch::new(client.clone());
    let filter = {
        let t = query.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_owned())
        }
    };
    search
        .search(filter, 25, None)
        .await
        .context("failed to query public room directory")?;

    let (items, _) = search.results();
    let mut out = Vec::with_capacity(items.len());
    for desc in items {
        let name = desc
            .name
            .as_deref()
            .map(collapse_single_line)
            .filter(|s| !s.is_empty())
            .or_else(|| desc.alias.as_ref().map(ToString::to_string))
            .unwrap_or_else(|| desc.room_id.to_string());
        let alias = desc
            .alias
            .map(|a| a.to_string())
            .unwrap_or_else(|| desc.room_id.to_string());
        let topic = desc
            .topic
            .as_deref()
            .map(collapse_single_line)
            .unwrap_or_default();
        let join_rule = format_join_rule_kind(&desc.join_rule);
        out.push(DirectoryRoomSnapshot {
            room_id: desc.room_id.to_string(),
            name,
            alias,
            topic,
            member_count: i32::try_from(desc.joined_members).unwrap_or(0),
            join_rule,
        });
    }
    Ok(out)
}

/// 获取指定房间地址/ID 的加入前预览信息。
pub async fn fetch_room_preview(client: &Client, addr: &str) -> Result<RoomPreviewSnapshot> {
    let trimmed = addr.trim();
    let room_or_alias = <&RoomOrAliasId>::try_from(trimmed)
        .map_err(|_| anyhow!("请输入有效的房间地址（如 #general:example.com）或房间 ID。"))?;
    let preview = client
        .get_room_preview(room_or_alias, Vec::new())
        .await
        .context("failed to fetch room preview")?;

    let name = preview
        .name
        .as_deref()
        .map(collapse_single_line)
        .filter(|s| !s.is_empty())
        .or_else(|| preview.canonical_alias.as_ref().map(ToString::to_string))
        .unwrap_or_else(|| preview.room_id.to_string());
    let join_rule_label = preview
        .join_rule
        .as_ref()
        .map(format_join_rule_summary)
        .unwrap_or_else(|| "未知".to_owned());
    let can_knock = matches!(
        preview.join_rule,
        Some(
            matrix_sdk::ruma::room::JoinRuleSummary::Knock
                | matrix_sdk::ruma::room::JoinRuleSummary::KnockRestricted(_)
        )
    );

    Ok(RoomPreviewSnapshot {
        name,
        topic: preview
            .topic
            .as_deref()
            .map(collapse_single_line)
            .unwrap_or_default(),
        member_count: i32::try_from(preview.num_joined_members).unwrap_or(0),
        join_rule: join_rule_label,
        can_knock,
    })
}

/// 向需要审批的房间提交敲门加入申请（Knock）。
pub async fn knock_room(
    client: &Client,
    addr: &str,
    reason: Option<String>,
) -> Result<OwnedRoomId> {
    let trimmed = addr.trim();
    let room_or_alias = <&RoomOrAliasId>::try_from(trimmed)
        .map_err(|_| anyhow!("请输入有效的房间地址或房间 ID。"))?;
    let clean_reason = reason.and_then(|r| {
        let t = r.trim().to_owned();
        if t.is_empty() { None } else { Some(t) }
    });
    let room = client
        .knock(room_or_alias.to_owned(), clean_reason, Vec::new())
        .await
        .context("failed to send knock request")?;
    Ok(room.room_id().to_owned())
}

fn format_join_rule_kind(kind: &matrix_sdk::ruma::room::JoinRuleKind) -> String {
    use matrix_sdk::ruma::room::JoinRuleKind;
    match kind {
        JoinRuleKind::Public => "公开".to_owned(),
        JoinRuleKind::Invite => "仅邀请".to_owned(),
        JoinRuleKind::Knock => "申请加入".to_owned(),
        JoinRuleKind::Restricted => "空间成员可加入".to_owned(),
        JoinRuleKind::KnockRestricted => "申请或空间成员".to_owned(),
        JoinRuleKind::Private => "私密".to_owned(),
        _ => "受限".to_owned(),
    }
}
