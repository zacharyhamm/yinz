//! The same cell layout is used in filters, mutations, schema defaults,
//! initial results and subsequent watch deliveries.
use super::*;
use yinz_types::plugin_data as db;

identity!(i64, ids::DataRevision, ids::DataRowId);
identity!(u64, ids::DataWatchId);
impl SequenceItem for i64 {
    const MIN_SIZE: usize = 1;
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Finite(u64);
impl Finite {
    fn new(value: f64) -> Result<Self> {
        ensure!(value.is_finite(), "nonfinite Postcard number");
        Ok(Self(value.to_bits()))
    }
}
impl<'a> Wire<'a> for Finite {
    fn read(r: &mut Reader<'a>, _: usize) -> Result<Self> {
        Self::new(f64::from_bits(r.take()?))
    }
    fn check(&self, _: &mut Budget, _: usize) -> Result<()> {
        Ok(())
    }
    fn write_layout(out: &mut String) {
        out.push_str("finite-f64-bits:var-u64");
    }
}
impl Project<'_, units::FractionalSeconds> for Finite {
    fn project(value: &units::FractionalSeconds) -> Result<Self> {
        Self::new(value.get())
    }
    fn guest(self) -> Result<units::FractionalSeconds> {
        Ok(units::FractionalSeconds::new(f64::from_bits(self.0)))
    }
}

// Commands and the two Git probe buffers have independent field limits.
// Data replies and events additionally share one allowance across all cells.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Binary<'a, const CELL: bool>(Bytes<'a>);
impl<'a, const CELL: bool> Wire<'a> for Binary<'a, CELL> {
    fn read(r: &mut Reader<'a>, depth: usize) -> Result<Self> {
        let value = Self(Bytes(r.slice()?));
        value.check(&mut r.budget, depth)?;
        Ok(value)
    }
    fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
        let Bytes(bytes) = self.0;
        ensure!(bytes.len() <= MAX_BYTES, "binary field exceeds 64 MiB");
        if CELL && !b.command {
            ensure!(
                bytes.len() <= MAX_BYTES - b.event_bytes,
                "aggregate blob limit"
            );
            b.event_bytes += bytes.len();
        }
        self.0.check(b, depth)
    }
    fn write_layout(out: &mut String) {
        write!(
            out,
            "len+raw-bytes(max={MAX_BYTES},aggregate-reply-event={CELL})"
        )
        .expect("write to string");
    }
}
impl<'a, const CELL: bool> Project<'a, Vec<u8>> for Binary<'a, CELL> {
    fn project(v: &'a Vec<u8>) -> Result<Self> {
        Ok(Self(Bytes(v)))
    }
    fn guest(self) -> Result<Vec<u8>> {
        let Bytes(bytes) = self.0;
        Ok(bytes.to_vec())
    }
}

variants!(ValueV1<'a> {
    Null(()), Int(i64), Real(Finite), Text(&'a str), Bool(bool), Blob(Binary<'a, true>)
});
impl SequenceItem for ValueV1<'_> {
    const MIN_SIZE: usize = 1;
}
impl<'a> Project<'a, db::DataValue> for ValueV1<'a> {
    fn project(v: &'a db::DataValue) -> Result<Self> {
        use db::DataValue::*;
        Ok(match v {
            Null => Self::Null(()),
            Int(i) => Self::Int(*i),
            Real(r) => Self::Real(Finite::new(*r)?),
            Text(t) => Self::Text(t),
            Bool(b) => Self::Bool(*b),
            Blob(bytes) => Self::Blob(Binary::project(bytes)?),
        })
    }
    fn guest(self) -> Result<db::DataValue> {
        use db::DataValue::*;
        Ok(match self {
            Self::Null(()) => Null,
            Self::Int(i) => Int(i),
            Self::Real(r) => Real(f64::from_bits(r.0)),
            Self::Text(t) => Text(t.into()),
            Self::Bool(b) => Bool(b),
            Self::Blob(bytes) => Blob(bytes.guest()?),
        })
    }
}
view!(RowsV1<'a> => db::DataRows {
    columns: Vec<&'a str>, rows: Vec<Vec<ValueV1<'a>>>, truncated: bool, next_cursor: Option<i64>
});
view!(Watch<'a> => db::DataWatchHandle { watch_id: u64, rows: RowsV1<'a> });
choices!(WatchMode => db::WatchMode { Rows, Ids });
choices!(Kind => db::AttrKind { Text, Int, Real, Bool, Blob, Json });
view!(Attribute<'a> => db::AttrDef {
    name: &'a str, kind: Kind, indexed: bool, full_text: bool, unique: bool,
    required: bool, default: Option<ValueV1<'a>>
});
view!(Entity<'a> => db::EntityDef { name: &'a str, version: u32, attrs: Vec<Attribute<'a>> });
view!(CatalogEntry<'a> => db::DataEntityInfo {
    namespace: &'a str, owner_plugin: &'a str, def: Entity<'a>
});
view!(Schema<'a> => db::DataSchemaInfo {
    namespace: &'a str, entity: &'a str, version: u32, created: bool, attrs_added: Vec<&'a str>,
    indexes_created: Vec<&'a str>, full_text_rebuilt: bool
});
view!(Applied => db::ApplyReport {
    rows_written: u64, rows_deleted: u64, ids: Vec<i64>, per_mutation: Vec<u64>
});

choices!(Sort => db::SortDir { Asc, Desc });
view!(Fetch<'a> => db::FetchRequest {
    namespace: Option<&'a str>, entity: &'a str, filter: Option<Predicate<'a>>,
    search: Option<&'a str>, sort: Vec<(&'a str, Sort)>, select: Vec<&'a str>,
    limit: u32, offset: u32, after_id: Option<i64>
});

// Unlike And/Or, Not has no sequence prefix. Charge that recursive edge
// explicitly before reading or allocating its child.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Negated<'a>(Box<Predicate<'a>>);
impl<'a> Wire<'a> for Negated<'a> {
    fn read(r: &mut Reader<'a>, depth: usize) -> Result<Self> {
        r.budget.sequence::<Predicate>(1, depth)?;
        Ok(Self(Box::read(r, depth + 1)?))
    }
    fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
        b.sequence::<Predicate>(1, depth)?;
        self.0.check(b, depth + 1)
    }
    fn write_layout(out: &mut String) {
        out.push_str("@Predicate(box)");
    }
}
recursive_child!(Branch, Predicate, db::Pred);
impl SequenceItem for Predicate<'_> {
    const MIN_SIZE: usize = 2;
}
macro_rules! predicates {
    ($($cmp:ident),+) => {
        variants!(Predicate<'a> {
            $($cmp((&'a str, ValueV1<'a>)),)+ In((&'a str, Vec<ValueV1<'a>>)),
            IsNull(&'a str), NotNull(&'a str), Prefix((&'a str, &'a str)), Contains((&'a str, &'a str)),
            And(Vec<Branch<'a>>), Or(Vec<Branch<'a>>), Not(Negated<'a>)
        });
        impl<'a> Project<'a, db::Pred> for Predicate<'a> {
            fn project(v: &'a db::Pred) -> Result<Self> {
                use db::Pred::*;
                Ok(match v {
                    $($cmp(k, v) => Self::$cmp((k, ValueV1::project(v)?)),)+
                    In(k, vs) => Self::In((k, Vec::project(vs)?)),
                    IsNull(k) => Self::IsNull(k),
                    NotNull(k) => Self::NotNull(k),
                    Prefix(k, v) => Self::Prefix((k, v)),
                    Contains(k, v) => Self::Contains((k, v)),
                    And(v) => Self::And(Vec::project(v)?),
                    Or(v) => Self::Or(Vec::project(v)?),
                    Not(v) => Self::Not(Negated(Box::project(v)?)),
                })
            }
            fn guest(self) -> Result<db::Pred> {
                use db::Pred::*;
                Ok(match self {
                    $(Self::$cmp((k, v)) => $cmp(k.into(), v.guest()?),)+
                    Self::In((k, vs)) => In(k.into(), vs.guest()?),
                    Self::IsNull(k) => IsNull(k.into()),
                    Self::NotNull(k) => NotNull(k.into()),
                    Self::Prefix((k, v)) => Prefix(k.into(), v.into()),
                    Self::Contains((k, v)) => Contains(k.into(), v.into()),
                    Self::And(v) => And(v.guest()?),
                    Self::Or(v) => Or(v.guest()?),
                    Self::Not(v) => Not(v.0.guest()?),
                })
            }
        }
    };
}
predicates!(Eq, Ne, Gt, Gte, Lt, Lte);

type Values<'a> = Vec<(&'a str, ValueV1<'a>)>;
macro_rules! mutations {
    ($($name:ident { $($field:ident: $ty:ty),+ }),+) => {
        $(record!($name { $($field: $ty),+ });)+
        variants!(Mutation<'a> { $($name($name<'a>)),+ });
        impl<'a> Project<'a, db::Mutation> for Mutation<'a> {
            fn project(v: &'a db::Mutation) -> Result<Self> {
                Ok(match v {
                    $(db::Mutation::$name { $($field),+ } => Self::$name($name {
                        $($field: <$ty>::project($field)?),+
                    })),+
                })
            }
            fn guest(self) -> Result<db::Mutation> {
                Ok(match self {
                    $(Self::$name(v) => db::Mutation::$name { $($field: v.$field.guest()?),+ }),+
                })
            }
        }
    };
}
mutations! {
    Put { entity: &'a str, uid: Option<&'a str>, values: Values<'a>, expect_rev: Option<i64> },
    Update { entity: &'a str, filter: Predicate<'a>, values: Values<'a>, expect_rev: Option<i64> },
    Delete { entity: &'a str, filter: Predicate<'a> },
    AssertRows { entity: &'a str, filter: Predicate<'a>, rows: Vec<(i64, i64)> }
}
impl SequenceItem for Mutation<'_> {
    const MIN_SIZE: usize = 4;
}

// Do not call the recursive domain depth() or serializer on unchecked input.
pub(in crate::postcard) fn check_filters(command: &d::PluginCommand) -> Result<()> {
    fn check(pred: &db::Pred, depth: usize) -> Result<()> {
        ensure!(depth < db::MAX_PRED_DEPTH, "filter nesting limit");
        match pred {
            db::Pred::Not(p) => check(p, depth + 1),
            db::Pred::And(ps) | db::Pred::Or(ps) => ps.iter().try_for_each(|p| check(p, depth + 1)),
            _ => Ok(()),
        }
    }
    use d::PluginCommand::*;
    match command {
        DataFetch { request } | DataCount { request } | DataWatch { request, .. } => {
            if let Some(p) = &request.filter {
                check(p, 0)?;
            }
        },
        DataApply { mutations, .. } => {
            for mutation in mutations {
                match mutation {
                    db::Mutation::Put { .. } => (),
                    db::Mutation::Update { filter, .. }
                    | db::Mutation::Delete { filter, .. }
                    | db::Mutation::AssertRows { filter, .. } => check(filter, 0)?,
                }
            }
        },
        _ => (),
    }
    Ok(())
}

record!(Changed { watch_id: u64, rows: RowsV1<'a>, truncated: bool });
variants!(EventV6<'a> { Previous(EventV5<'a>), PluginDataChanged(Changed<'a>) });
record!(DeliveryV6 { call: Call<'a>, event: EventV6<'a> });
impl<'a> EventV6<'a> {
    pub(in crate::postcard) fn project(event: &'a Event) -> Result<Self> {
        Ok(match event {
            Event::PluginDataChanged {
                watch_id,
                rows,
                truncated,
            } => Self::PluginDataChanged(Changed {
                watch_id: watch_id.get(),
                rows: RowsV1::project(rows)?,
                truncated: *truncated,
            }),
            _ => Self::Previous(EventV5::project(event)?),
        })
    }
    pub(in crate::postcard) fn guest(self, worker: bool) -> Result<crate::v1::Operation> {
        use crate::v1::Operation;
        let change = match self {
            Self::Previous(EventV5::PluginDataChanged(_)) => {
                anyhow::bail!("expected typed data event")
            },
            Self::Previous(event) => return event.guest(worker),
            Self::PluginDataChanged(change) => change,
        };
        let event = Box::new(Event::PluginDataChanged {
            watch_id: change.watch_id.guest()?,
            rows: change.rows.guest()?,
            truncated: change.truncated,
        });
        Ok(if worker {
            Operation::WorkerEvent { event }
        } else {
            Operation::ParentUpdate { event }
        })
    }
}
