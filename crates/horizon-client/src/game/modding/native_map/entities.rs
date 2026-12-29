//! An entity request borrows the client only for the first visible frame.
//! Terrain runs first. Even a fully consumed tick permits one small batch.
use super::*;
use crate::game::{
    commands::Target,
    entity::{Entity as _, EntityHandle, EntityIdCursor},
};
use horizon_client::join_seq::residency::table::EntityLookup;
use horizon_core::geometry::{Aabb, Vec3};

pub(super) type Cursor = Option<EntityIdCursor>;

pub(super) struct Entities<'a, 'g> {
    pub game: &'a Game<'g>,
    pub cursor: &'a mut Cursor,
    pub budget: Tick,
    pub bounds: Option<Aabb>,
}

impl Entities<'_, '_> {
    fn level(&self) -> Option<mod_api::LevelRef> {
        let game = self.game;
        let level = game.native_client_level()?;
        (game.options.execution_role.is_client()
            && game.map_level() == self.budget.level
            && game.level_handle_current(level))
        .then_some(level)
    }
}

impl EntityRead for Entities<'_, '_> {
    fn resolve(&self, id: u32, instance: u64) -> Option<EntitySample> {
        let game = self.game;
        let level = self.level()?;
        let remote = game.remote.as_ref()?;
        if id as i32 == remote.entity_id || remote.entities.get(&(id as i32))?.instance != instance
        {
            return None;
        }
        // Use the same resident index as level_entity, in this client's level.
        // Rechecking a whole batch by repeated linear id searches stalls farms.
        let EntityLookup::Found { location, value } = game.server_resident_entity(id) else {
            return None;
        };
        if location.owner.dimension != game.dim.key() {
            return None;
        }
        let (position, item) = match value {
            Target::Mob(_) => {
                let body = &game.mobs[game.mobs.locate(location.join)?];
                if body.is_removed() || self.bounds.is_some_and(|b| !b.intersects(body.bounds())) {
                    return None;
                }
                (body.position, None)
            }
            Target::Item(_) => {
                let body = &game.dropped[game.dropped.locate(location.join)?];
                if body.is_removed() || self.bounds.is_some_and(|b| !b.intersects(body.bounds())) {
                    return None;
                }
                (body.position, Some(body.stack.item.to_string()))
            }
            _ => {
                let handle = mod_api::EntityRef::new(level.epoch(), id);
                let target = game.native_client_entity_target(handle)?;
                if let Some(bounds) = self.bounds
                    && !game.selector_target_bounds(target).map_or_else(
                        || game.client_dragon_in(bounds) == Some(id),
                        |body| bounds.intersects(body),
                    )
                {
                    return None;
                }
                return Some(EntitySample {
                    id,
                    instance,
                    position: game.entity_position(handle)?,
                    kind: game.entity_kind(handle)?.id(game),
                    item: None,
                });
            }
        };
        Some(EntitySample {
            id,
            instance,
            position: [position.x, position.y, position.z],
            kind: remote.tracked(id as i32)?.0.to_owned(),
            item,
        })
    }

    fn visit(
        &mut self,
        min: [f64; 3],
        max: [f64; 3],
        accept: &mut dyn FnMut(&[EntitySample]) -> bool,
    ) -> EntityStatus {
        let game = self.game;
        if self.level().is_none() || !min.iter().chain(&max).all(|n| n.is_finite()) {
            *self.cursor = None;
            return EntityStatus::Unavailable;
        }
        let remote = game.remote.as_ref().unwrap();
        let bounds = Aabb::new(
            Vec3::new(min[0], min[1], min[2]),
            Vec3::new(max[0], max[1], max[2]),
        );
        self.bounds = Some(bounds);
        let start = Instant::now();
        let mut bytes = self.budget.bytes;
        let mut checked = 0;
        let mut stopped = false;
        let mut batch = Vec::with_capacity(32);
        let cursor = self.cursor.get_or_insert_with(|| game.entity_id_cursor());
        let complete = game.visit_listed_entities(bounds, cursor, |hit| {
            checked += 1;
            bytes = bytes.saturating_sub(size_of::<u32>());
            if let Some((id, p, handle)) = hit
                && id as i32 != remote.entity_id
                && let Some((kind, _)) = remote.tracked(id as i32)
            {
                let item = match handle {
                    EntityHandle::Item(i) => Some(game.dropped[i].stack.item.to_string()),
                    _ => None,
                };
                bytes = bytes.saturating_sub(
                    size_of::<EntitySample>() + kind.len() + item.as_ref().map_or(0, String::len),
                );
                batch.push(EntitySample {
                    id,
                    instance: remote.entities[&(id as i32)].instance,
                    position: [p.x, p.y, p.z],
                    kind: kind.to_owned(),
                    item,
                });
                if batch.len() == 32 {
                    stopped = !accept(&batch);
                    batch.clear();
                }
            }
            !stopped
                && (checked < 8
                    || (bytes >= size_of::<EntitySample>()
                        && start.elapsed() < Duration::from_micros(self.budget.micros)))
        });
        if complete
            && let Some(id) = game.client_dragon_in(bounds)
            && let Some(t) = remote.entities.get(&(id as i32))
            && let Some(sample) = self.resolve(id, t.instance)
        {
            batch.push(sample);
        }
        if !batch.is_empty() && !accept(&batch) {
            stopped = true;
        }
        if stopped || complete {
            *self.cursor = None;
        }
        if stopped {
            EntityStatus::Stopped
        } else if complete {
            EntityStatus::Complete
        } else {
            EntityStatus::Exhausted
        }
    }
}
