use std::collections::{BTreeMap, BTreeSet};

pub type ModuleId = u8;
pub type GroupId = u32;

pub struct Module {
    pub id: ModuleId,
    group: Option<GroupId>,
}

impl Module {
    pub fn group(&self) -> Option<GroupId> {
        self.group
    }

    pub fn label(&self) -> String {
        format!("HPDCI-{:03}", self.id)
    }
}

pub struct Group {
    member_count: usize,
    total_current_a: f64,
    enabled: bool,
}

impl Group {
    pub fn member_count(&self) -> usize {
        self.member_count
    }

    pub fn total_current_a(&self) -> f64 {
        self.total_current_a
    }

    pub fn per_module_current_a(&self) -> f64 {
        self.total_current_a / self.member_count as f64
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn label(id: GroupId) -> String {
        format!("Group {id}")
    }
}

pub struct Field {
    modules: Vec<Module>,
    groups: BTreeMap<GroupId, Group>,
    next_group: GroupId,
    pub trigger_module: Option<ModuleId>,
}

impl Field {
    pub fn simulated(count: u8) -> Self {
        Self {
            modules: (0..count).map(|id| Module { id, group: None }).collect(),
            groups: BTreeMap::new(),
            next_group: 1,
            trigger_module: None,
        }
    }

    pub fn modules(&self) -> &[Module] {
        &self.modules
    }

    pub fn discover(&mut self, id: ModuleId) {
        if let Err(index) = self.modules.binary_search_by_key(&id, |module| module.id) {
            self.modules.insert(index, Module { id, group: None });
        }
    }

    pub fn groups(&self) -> &BTreeMap<GroupId, Group> {
        &self.groups
    }

    pub fn create_group(&mut self, selection: &BTreeSet<ModuleId>) -> Option<GroupId> {
        if selection.is_empty()
            || selection.iter().any(|id| {
                !self
                    .modules
                    .iter()
                    .any(|module| module.id == *id && module.group.is_none())
            })
        {
            return None;
        }

        let id = self.next_group;
        self.next_group += 1;
        for module in &mut self.modules {
            if selection.contains(&module.id) {
                module.group = Some(id);
            }
        }
        self.groups.insert(
            id,
            Group {
                member_count: selection.len(),
                total_current_a: 0.0,
                enabled: false,
            },
        );
        Some(id)
    }

    pub fn set_current(&mut self, id: GroupId, total_a: f64) -> bool {
        if !total_a.is_finite() || total_a < 0.0 {
            return false;
        }
        let Some(group) = self.groups.get_mut(&id) else {
            return false;
        };
        group.total_current_a = total_a;
        true
    }

    pub fn set_enabled(&mut self, id: GroupId, enabled: bool) {
        if let Some(group) = self.groups.get_mut(&id) {
            group.enabled = enabled;
        }
    }

    pub fn dissolve_group(&mut self, id: GroupId) {
        self.groups.remove(&id);
        for module in &mut self.modules {
            if module.group == Some(id) {
                module.group = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_splits_current_evenly_and_rejects_overlapping_membership() {
        let mut field = Field::simulated(128);
        let id = field.create_group(&BTreeSet::from([0, 1, 2, 127])).unwrap();
        assert!(field.set_current(id, 1_000.0));
        assert_eq!(field.groups()[&id].per_module_current_a(), 250.0);
        assert!(field.create_group(&BTreeSet::from([2, 3])).is_none());
        assert_eq!(field.modules()[3].group(), None);
        assert!(!field.set_current(id, f64::INFINITY));
        assert!(!field.set_current(id, -1.0));
        assert_eq!(field.groups()[&id].total_current_a(), 1_000.0);

        field.dissolve_group(id);
        assert!(field.create_group(&BTreeSet::from([127])).is_some());
    }
}
