use std::sync::Arc;

use anyhow::{Context, Result};
use matrix_sdk::{Client, RoomState, ruma::OwnedRoomId};
use matrix_sdk_ui::spaces::{SpaceRoom, SpaceService};
use tracing::warn;

use crate::{
    bridge::{SpaceChildRoomSnapshot, SpaceSnapshot},
    format::{avatar_initial, collapse_single_line, color_rgb_for_id},
    matrix::media::MediaCache,
};

/// 将官方 `SpaceService` 产出的 `SpaceRoom` 列表映射为左侧空间栏快照。
pub async fn build_space_snapshots_from_service(
    client: &Client,
    space_service: &SpaceService,
    media: &MediaCache,
) -> Vec<SpaceSnapshot> {
    let top_spaces = space_service.top_level_joined_spaces().await;
    let all_rooms = client.rooms();

    let mut result = Vec::with_capacity(top_spaces.len());
    for space in top_spaces {
        let space_id = space.room_id.to_string();
        let name = {
            let clean = collapse_single_line(&space.display_name);
            if clean.is_empty() {
                space_id.clone()
            } else {
                clean
            }
        };
        let avatar = match &space.avatar_url {
            Some(mxc) => media.get(&format!("avatar:{mxc}")).await,
            None => None,
        };

        // 统计归属该顶层空间的已加入子房间未读数
        let mut unread: usize = 0;
        for room in &all_rooms {
            if room.state() != RoomState::Joined || room.is_space() {
                continue;
            }
            if room.num_unread_messages() == 0 && room.num_unread_notifications() == 0 {
                continue;
            }
            let ancestors = space_service.top_level_ancestors_of(room.room_id()).await;
            if ancestors.iter().any(|a| *a == space.room_id) {
                unread += 1;
            }
        }

        result.push(SpaceSnapshot {
            space_id: space_id.clone(),
            name: name.clone(),
            avatar_letter: avatar_initial(&name),
            avatar_rgb: color_rgb_for_id(&space_id),
            avatar,
            unread_count: i32::try_from(unread).unwrap_or(99),
        });
    }
    result
}

/// 拉取指定空间下的子房间（包含尚未加入的子房间），供用户在空间探索弹窗中一键加入。
pub async fn load_space_children(
    client: &Client,
    space_service: &Arc<SpaceService>,
    space_id: &OwnedRoomId,
) -> Result<Vec<SpaceChildRoomSnapshot>> {
    let room_list = space_service.space_room_list(space_id.clone()).await;
    if let Err(err) = room_list.paginate().await {
        warn!(?err, %space_id, "failed to paginate space room hierarchy");
    }

    let items: Vec<SpaceRoom> = room_list.rooms().await;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let is_joined = client
            .get_room(&item.room_id)
            .is_some_and(|r| r.state() == RoomState::Joined);
        let is_space = matches!(
            item.room_type,
            Some(matrix_sdk::ruma::room::RoomType::Space)
        );
        let join_rule = item
            .join_rule
            .as_ref()
            .map(format_join_rule_summary)
            .unwrap_or_else(|| "未知".to_owned());
        out.push(SpaceChildRoomSnapshot {
            room_id: item.room_id.to_string(),
            name: collapse_single_line(&item.display_name),
            topic: item
                .topic
                .as_deref()
                .map(collapse_single_line)
                .unwrap_or_default(),
            canonical_alias: item
                .canonical_alias
                .map(|a| a.to_string())
                .unwrap_or_default(),
            member_count: i32::try_from(item.num_joined_members).unwrap_or(0),
            is_joined,
            is_space,
            join_rule,
        });
    }
    Ok(out)
}

/// 使用 `SpaceService::leave_space` 退出指定空间（可选择仅退出空间本身）。
pub async fn leave_space(space_service: &SpaceService, space_id: &OwnedRoomId) -> Result<()> {
    let handle = space_service
        .leave_space(space_id)
        .await
        .context("failed to prepare leave space handle")?;
    handle
        .leave(|r| r.space_room.room_id == *space_id)
        .await
        .context("failed to leave space")?;
    Ok(())
}

pub fn format_join_rule_summary(
    rule: &matrix_sdk::ruma::room::JoinRuleSummary,
) -> String {
    use matrix_sdk::ruma::room::JoinRuleSummary;
    match rule {
        JoinRuleSummary::Public => "公开".to_owned(),
        JoinRuleSummary::Invite => "仅邀请".to_owned(),
        JoinRuleSummary::Knock => "申请加入".to_owned(),
        JoinRuleSummary::Restricted(_) => "空间成员可加入".to_owned(),
        JoinRuleSummary::KnockRestricted(_) => "申请或空间成员".to_owned(),
        JoinRuleSummary::Private => "私密".to_owned(),
        _ => "受限".to_owned(),
    }
}
