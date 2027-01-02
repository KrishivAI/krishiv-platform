// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Spark Connect messages the statement path sends and reads, written by hand: only the fields this client
//! uses, with the field numbers of Spark Connect 4.3's `base.proto`, `relations.proto` and `types.proto` (the
//! engine's `proto/spark-connect/4.3/spark/connect/`), plus `google.rpc.Status` and `ErrorInfo`. Fields left out
//! are skipped when they arrive.
//!
//! **No prost derive:** `prost-derive` depends on `anyhow`, which `deny.toml` bans; the `message!` macro writes
//! each `prost::Message` impl with `prost::encoding`'s field functions instead. A `oneof` is written as one
//! optional field per arm the client uses: on the wire a oneof is only its fields, so the bytes are the same (set
//! at most one arm when sending; when reading, any arm not listed is skipped and its fields stay `None`).

use std::collections::BTreeMap;

/// A proto3 implicit-presence field is sent only when it is not its type's default.
fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

/// One field's encode, merge and length, by its kind: `scalar` (proto3 implicit presence: sent when not the
/// default), `optional` (sent when `Some`, proto3 `optional` or a message field), `repeated`, `map` (string to
/// string).
macro_rules! field {
    (encode scalar $m:ident, $tag:literal, $v:expr, $buf:ident) => {
        if !is_default($v) {
            ::prost::encoding::$m::encode($tag, $v, $buf);
        }
    };
    (encode optional $m:ident, $tag:literal, $v:expr, $buf:ident) => {
        if let Some(v) = $v {
            ::prost::encoding::$m::encode($tag, v, $buf);
        }
    };
    (encode repeated $m:ident, $tag:literal, $v:expr, $buf:ident) => {
        ::prost::encoding::$m::encode_repeated($tag, $v, $buf);
    };
    (encode map $m:ident, $tag:literal, $v:expr, $buf:ident) => {
        ::prost::encoding::btree_map::encode(
            ::prost::encoding::$m::encode,
            ::prost::encoding::$m::encoded_len,
            ::prost::encoding::$m::encode,
            ::prost::encoding::$m::encoded_len,
            $tag,
            $v,
            $buf,
        );
    };
    (merge scalar $m:ident, $wt:ident, $v:expr, $buf:ident, $ctx:ident) => {
        ::prost::encoding::$m::merge($wt, $v, $buf, $ctx)
    };
    (merge optional $m:ident, $wt:ident, $v:expr, $buf:ident, $ctx:ident) => {
        ::prost::encoding::$m::merge($wt, $v.get_or_insert_with(Default::default), $buf, $ctx)
    };
    (merge repeated $m:ident, $wt:ident, $v:expr, $buf:ident, $ctx:ident) => {
        ::prost::encoding::$m::merge_repeated($wt, $v, $buf, $ctx)
    };
    (merge map $m:ident, $wt:ident, $v:expr, $buf:ident, $ctx:ident) => {{
        ::prost::encoding::check_wire_type(::prost::encoding::WireType::LengthDelimited, $wt)?;
        ::prost::encoding::btree_map::merge(
            ::prost::encoding::$m::merge,
            ::prost::encoding::$m::merge,
            $v,
            $buf,
            $ctx,
        )
    }};
    (len scalar $m:ident, $tag:literal, $v:expr) => {
        if is_default($v) {
            0
        } else {
            ::prost::encoding::$m::encoded_len($tag, $v)
        }
    };
    (len optional $m:ident, $tag:literal, $v:expr) => {
        $v.as_ref()
            .map_or(0, |v| ::prost::encoding::$m::encoded_len($tag, v))
    };
    (len repeated $m:ident, $tag:literal, $v:expr) => {
        ::prost::encoding::$m::encoded_len_repeated($tag, $v)
    };
    (len map $m:ident, $tag:literal, $v:expr) => {
        ::prost::encoding::btree_map::encoded_len(
            ::prost::encoding::$m::encoded_len,
            ::prost::encoding::$m::encoded_len,
            $tag,
            $v,
        )
    };
}

/// A message struct and its `prost::Message` impl: each field `name: Type = tag kind module`, `module` one of
/// `prost::encoding`'s (`string`, `bool`, `int32`, `int64`, `uint32`, `double`, `bytes`, `message`).
macro_rules! message {
    (
        $(#[$m:meta])*
        $name:ident {
            $($(#[$fm:meta])* $field:ident : $ty:ty = $tag:literal $kind:ident $module:ident),* $(,)?
        }
    ) => {
        $(#[$m])*
        #[derive(Clone, Debug, Default, PartialEq)]
        pub struct $name {
            $($(#[$fm])* pub $field: $ty,)*
        }

        impl ::prost::Message for $name {
            fn encode_raw(&self, buf: &mut impl ::prost::bytes::BufMut) {
                let _ = &buf; // a message without fields writes nothing
                $(field!(encode $kind $module, $tag, &self.$field, buf);)*
            }

            fn merge_field(
                &mut self,
                tag: u32,
                wire_type: ::prost::encoding::WireType,
                buf: &mut impl ::prost::bytes::Buf,
                ctx: ::prost::encoding::DecodeContext,
            ) -> Result<(), ::prost::DecodeError> {
                match tag {
                    $($tag => field!(merge $kind $module, wire_type, &mut self.$field, buf, ctx),)*
                    _ => ::prost::encoding::skip_field(wire_type, tag, buf, ctx),
                }
            }

            fn encoded_len(&self) -> usize {
                0 $(+ field!(len $kind $module, $tag, &self.$field))*
            }

            fn clear(&mut self) {
                *self = Self::default();
            }
        }
    };
}

message! {
    /// `spark.connect.UserContext`.
    UserContext {
        /// The principal the session is opened for.
        user_id: String = 1 scalar string,
        /// Its display name (left empty: the platform sends no names).
        user_name: String = 2 scalar string,
    }
}

message! {
    /// `Expression.Literal.Decimal`: the value as text, with its type's precision and scale.
    LiteralDecimal {
        /// The digits, with a sign and a point when it has them.
        value: String = 1 scalar string,
        /// The type's precision.
        precision: Option<i32> = 2 optional int32,
        /// The type's scale.
        scale: Option<i32> = 3 optional int32,
    }
}

message! {
    /// `Expression.Literal.Array`.
    LiteralArray {
        /// The element's type (deprecated in Spark 4.1 for the root literal's `data_type`, which this client sends
        /// as well; every engine reads this one).
        element_type: Option<DataType> = 1 optional message,
        /// The elements, in order.
        elements: Vec<Literal> = 2 repeated message,
    }
}

message! {
    /// `Expression.Literal`: the `literal_type` arms a statement parameter uses (set exactly one), and the
    /// literal's own type.
    Literal {
        /// `null = 1`: a null of this type.
        null: Option<DataType> = 1 optional message,
        /// `boolean = 3`.
        boolean: Option<bool> = 3 optional bool,
        /// `integer = 6`.
        integer: Option<i32> = 6 optional int32,
        /// `long = 7`.
        long: Option<i64> = 7 optional int64,
        /// `double = 11`.
        double: Option<f64> = 11 optional double,
        /// `decimal = 12`.
        decimal: Option<LiteralDecimal> = 12 optional message,
        /// `string = 13`.
        string: Option<String> = 13 optional string,
        /// `date = 16`: days since 1970-01-01.
        date: Option<i32> = 16 optional int32,
        /// `timestamp = 17`: microseconds since the epoch.
        timestamp: Option<i64> = 17 optional int64,
        /// `timestamp_ntz = 18`: microseconds since 1970-01-01T00:00 of a wall clock.
        timestamp_ntz: Option<i64> = 18 optional int64,
        /// `array = 22`.
        array: Option<LiteralArray> = 22 optional message,
        /// `data_type = 100`: the literal's type (Spark 4.1+), sent on an array.
        data_type: Option<DataType> = 100 optional message,
    }
}

message! {
    /// One entry of `SQL.named_arguments` (`map<string, Expression>`: on the wire a map is its entries, each a
    /// message with the key as field 1 and the value as field 2).
    NamedArgument {
        /// The parameter's name, without the colon.
        key: String = 1 scalar string,
        /// Its value.
        value: Option<Expression> = 2 optional message,
    }
}

message! {
    /// `spark.connect.SQL`: the text and its parameters, named (`:name`) or positional (`?`), never both. The
    /// deprecated `args` and `pos_args` are not sent.
    Sql {
        /// The statement text.
        query: String = 1 scalar string,
        /// `named_arguments = 4`.
        named_arguments: Vec<NamedArgument> = 4 repeated message,
        /// `pos_arguments = 5`.
        pos_arguments: Vec<Expression> = 5 repeated message,
    }
}

message! {
    /// `spark.connect.SetCurrentCatalog`.
    SetCurrentCatalog {
        /// The catalog (never a namespace).
        catalog_name: String = 1 scalar string,
    }
}

message! {
    /// `spark.connect.Catalog`: only the `cat_type` arm `set_current_catalog`.
    Catalog {
        /// `set_current_catalog = 25`.
        set_current_catalog: Option<SetCurrentCatalog> = 25 optional message,
    }
}

message! {
    /// `Read.DataSource`: files read by path, which only a load's plan does ([`crate::load`]).
    DataSource {
        /// The format's name.
        format: Option<String> = 1 optional string,
        /// The reader's options.
        options: BTreeMap<String, String> = 3 map string,
        /// The files.
        paths: Vec<String> = 4 repeated string,
    }
}

message! {
    /// `spark.connect.Read`: only the `read_type` arm `data_source`.
    Read {
        /// `data_source = 2`.
        data_source: Option<DataSource> = 2 optional message,
    }
}

message! {
    /// `Expression.UnresolvedAttribute`.
    UnresolvedAttribute {
        /// The name as Spark's parser reads one: quoted.
        unparsed_identifier: String = 1 scalar string,
    }
}

message! {
    /// `Expression.Alias`.
    Alias {
        /// What is named.
        expr: Option<Box<Expression>> = 1 optional message,
        /// The name's parts, as they are.
        name: Vec<String> = 2 repeated string,
    }
}

message! {
    /// `Expression.Cast`, to a type by its text.
    Cast {
        /// What is cast.
        expr: Option<Box<Expression>> = 1 optional message,
        /// The type, in Spark's DDL words.
        type_str: Option<String> = 3 optional string,
        /// `EvalMode`: 2 ANSI (a value that does not fit fails), 3 TRY (it becomes NULL).
        eval_mode: i32 = 4 scalar int32,
    }
}

message! {
    /// `spark.connect.Expression`: the `expr_type` arms this client sends: `literal` for a statement parameter, the
    /// others for a load.
    Expression {
        /// `literal = 1`.
        literal: Option<Literal> = 1 optional message,
        /// `unresolved_attribute = 2`.
        unresolved_attribute: Option<UnresolvedAttribute> = 2 optional message,
        /// `alias = 6`.
        alias: Option<Alias> = 6 optional message,
        /// `cast = 7`.
        cast: Option<Cast> = 7 optional message,
    }
}

message! {
    /// `spark.connect.Project`.
    Project {
        /// The rows.
        input: Option<Box<Relation>> = 1 optional message,
        /// The columns.
        expressions: Vec<Expression> = 3 repeated message,
    }
}

message! {
    /// `spark.connect.Limit`.
    Limit {
        /// The rows.
        input: Option<Box<Relation>> = 1 optional message,
        /// The most rows.
        limit: i32 = 2 scalar int32,
    }
}

message! {
    /// `spark.connect.WriteOperationV2`.
    WriteOperationV2 {
        /// The rows to write.
        input: Option<Relation> = 1 optional message,
        /// The table, as Spark's parser reads a name: each part quoted.
        table_name: String = 2 scalar string,
        /// The write's options.
        options: BTreeMap<String, String> = 5 map string,
        /// `Mode`: 4 is append.
        mode: i32 = 7 scalar int32,
    }
}

message! {
    /// `spark.connect.Command`: the `command_type` arms `write_operation_v2`, `sql_command` and `pipeline_command`.
    Command {
        /// `write_operation_v2 = 4`.
        write_operation_v2: Option<WriteOperationV2> = 4 optional message,
        /// `sql_command = 5`.
        sql_command: Option<SqlCommand> = 5 optional message,
        /// `pipeline_command = 19`.
        pipeline_command: Option<PipelineCommand> = 19 optional message,
    }
}

message! {
    /// `spark.connect.PipelineCommand`: the `command_type` arms a dry run sends (set exactly one).
    PipelineCommand {
        /// `create_dataflow_graph = 1`.
        create_dataflow_graph: Option<CreateDataflowGraph> = 1 optional message,
        /// `drop_dataflow_graph = 4`.
        drop_dataflow_graph: Option<DropDataflowGraph> = 4 optional message,
        /// `start_run = 5`.
        start_run: Option<StartRun> = 5 optional message,
        /// `define_sql_graph_elements = 6`.
        define_sql_graph_elements: Option<DefineSqlGraphElements> = 6 optional message,
    }
}

message! {
    /// `PipelineCommand.CreateDataflowGraph`.
    CreateDataflowGraph {
        /// The catalog an unqualified name is in.
        default_catalog: Option<String> = 1 optional string,
        /// The schema an unqualified name is in.
        default_database: Option<String> = 2 optional string,
        /// The settings every flow of the graph runs with.
        sql_conf: BTreeMap<String, String> = 5 map string,
    }
}

message! {
    /// `PipelineCommand.DropDataflowGraph`.
    DropDataflowGraph {
        /// The graph to drop.
        dataflow_graph_id: Option<String> = 1 optional string,
    }
}

message! {
    /// `PipelineCommand.DefineSqlGraphElements`: the datasets and flows one SQL file defines.
    DefineSqlGraphElements {
        /// The graph they go into.
        dataflow_graph_id: Option<String> = 1 optional string,
        /// The file's path, which the engine names in a problem.
        sql_file_path: Option<String> = 2 optional string,
        /// The file's text.
        sql_text: Option<String> = 3 optional string,
    }
}

message! {
    /// `PipelineCommand.StartRun`.
    StartRun {
        /// The graph to run.
        dataflow_graph_id: Option<String> = 1 optional string,
        /// Check the graph and run nothing.
        dry: Option<bool> = 5 optional bool,
        /// Where the run keeps its checkpoints: an absolute URI.
        storage: Option<String> = 6 optional string,
    }
}

message! {
    /// `spark.connect.PipelineCommandResult`: the result arm read.
    PipelineCommandResult {
        /// `create_dataflow_graph_result = 1`.
        create_dataflow_graph_result: Option<CreateDataflowGraphResult> = 1 optional message,
    }
}

message! {
    /// `PipelineCommandResult.CreateDataflowGraphResult`.
    CreateDataflowGraphResult {
        /// The new graph's id.
        dataflow_graph_id: Option<String> = 1 optional string,
    }
}

message! {
    /// `spark.connect.PipelineEventResult`.
    PipelineEventResult {
        /// The event.
        event: Option<PipelineEvent> = 1 optional message,
    }
}

message! {
    /// `spark.connect.PipelineEvent`: its message (the time is skipped).
    PipelineEvent {
        /// What the run says.
        message: Option<String> = 2 optional string,
    }
}

message! {
    /// `spark.connect.Relation`: the `rel_type` arms this client sends.
    Relation {
        /// `read = 2`.
        read: Option<Read> = 2 optional message,
        /// `project = 3`.
        project: Option<Project> = 3 optional message,
        /// `limit = 8`.
        limit: Option<Limit> = 8 optional message,
        /// `sql = 10`.
        sql: Option<Sql> = 10 optional message,
        /// `catalog = 200`.
        catalog: Option<Catalog> = 200 optional message,
    }
}

message! {
    /// `spark.connect.SqlCommand`: the statement as a relation.
    SqlCommand {
        /// `input = 6`.
        input: Option<Relation> = 6 optional message,
    }
}

message! {
    /// `spark.connect.Plan`: the `op_type` arms `root` and `command`.
    Plan {
        /// `root = 1`.
        root: Option<Relation> = 1 optional message,
        /// `command = 2`.
        command: Option<Command> = 2 optional message,
    }
}

message! {
    /// `spark.connect.ReattachOptions`.
    ReattachOptions {
        /// The operation outlives its first stream.
        reattachable: bool = 1 scalar bool,
    }
}

message! {
    /// `ExecutePlanRequest.RequestOption`: only the arm `reattach_options`.
    RequestOption {
        /// `reattach_options = 1`.
        reattach_options: Option<ReattachOptions> = 1 optional message,
    }
}

message! {
    /// `spark.connect.ExecutePlanRequest`.
    ExecutePlanRequest {
        /// The client's session id.
        session_id: String = 1 scalar string,
        /// Who the session is for.
        user_context: Option<UserContext> = 2 optional message,
        /// The plan.
        plan: Option<Plan> = 3 optional message,
        /// The client's name.
        client_type: Option<String> = 4 optional string,
        /// Options (reattachable).
        request_options: Vec<RequestOption> = 5 repeated message,
        /// The client's operation id.
        operation_id: Option<String> = 6 optional string,
        /// The operation's tags. None holds a comma.
        tags: Vec<String> = 7 repeated string,
        /// The server-side id the session must still have.
        client_observed_server_side_session_id: Option<String> = 8 optional string,
    }
}

message! {
    /// `ExecutePlanResponse.ArrowBatch`.
    ArrowBatch {
        /// Rows in `data`.
        row_count: i64 = 1 scalar int64,
        /// An Arrow IPC stream: the schema and one batch.
        data: Vec<u8> = 2 scalar bytes,
        /// The batch's first row in the result.
        start_offset: Option<i64> = 3 optional int64,
    }
}

message! {
    /// `ExecutePlanResponse.SqlCommandResult`.
    SqlCommandResult {
        /// A command's rows (an arm not read here), or for a query its own `sql` relation: the engine only analyzed it.
        relation: Option<Relation> = 1 optional message,
    }
}

message! {
    /// `ExecutePlanResponse.ResultComplete`.
    ResultComplete {}
}

message! {
    /// `DataType.String`: its collation (`UTF8_BINARY` and empty are the default).
    StringType {
        /// The collation's name.
        collation: String = 2 scalar string,
    }
}

message! {
    /// `DataType.YearMonthInterval` and `DataType.DayTimeInterval` (the same fields): the interval's first and last
    /// field, Spark's codes (year-month: 0 YEAR, 1 MONTH; day-time: 0 DAY, 1 HOUR, 2 MINUTE, 3 SECOND).
    IntervalType {
        /// The first field; `None` is the type's widest.
        start_field: Option<i32> = 1 optional int32,
        /// The last field; `None` is the type's narrowest.
        end_field: Option<i32> = 2 optional int32,
    }
}

message! {
    /// `DataType.Time`.
    TimeType {
        /// Digits of a second's fraction (0 to 6); `None` is 6.
        precision: Option<i32> = 1 optional int32,
    }
}

message! {
    /// `DataType.Array`.
    ArrayType {
        /// The element's type.
        element_type: Option<Box<DataType>> = 1 optional message,
        /// Whether an element may be null.
        contains_null: bool = 2 scalar bool,
    }
}

message! {
    /// `DataType.StructField`.
    StructField {
        /// The field's name.
        name: String = 1 scalar string,
        /// The field's type.
        data_type: Option<Box<DataType>> = 2 optional message,
    }
}

message! {
    /// `DataType.Struct`.
    StructType {
        /// The fields, in order.
        fields: Vec<StructField> = 1 repeated message,
    }
}

message! {
    /// `DataType.Map`.
    MapType {
        /// The key's type.
        key_type: Option<Box<DataType>> = 1 optional message,
        /// The value's type.
        value_type: Option<Box<DataType>> = 2 optional message,
    }
}

message! {
    /// A `DataType` arm that says nothing but its kind (`DataType.Boolean`, `DataType.Long`, ...).
    PlainType {
        /// `type_variation_reference` (never set by this client).
        type_variation_reference: u32 = 1 scalar uint32,
    }
}

message! {
    /// `DataType.Decimal`.
    DecimalType {
        /// The scale; `None` is 0.
        scale: Option<i32> = 1 optional int32,
        /// The precision; `None` is 10.
        precision: Option<i32> = 2 optional int32,
    }
}

message! {
    /// `spark.connect.DataType` (`types.proto`). Read: only the arms whose Spark type says more than its Arrow type
    /// (collation, interval fields, a time's precision) and the nested arms that can hold them; any other arm is
    /// skipped, and the type is then read from the Arrow schema alone. Sent: the arms a statement parameter's type
    /// uses (set exactly one).
    DataType {
        /// `null = 1`.
        null: Option<PlainType> = 1 optional message,
        /// `boolean = 3`.
        boolean: Option<PlainType> = 3 optional message,
        /// `integer = 6`.
        integer: Option<PlainType> = 6 optional message,
        /// `long = 7`.
        long: Option<PlainType> = 7 optional message,
        /// `double = 9`.
        double: Option<PlainType> = 9 optional message,
        /// `decimal = 10`.
        decimal: Option<DecimalType> = 10 optional message,
        /// `date = 14`.
        date: Option<PlainType> = 14 optional message,
        /// `timestamp = 15`.
        timestamp: Option<PlainType> = 15 optional message,
        /// `timestamp_ntz = 16`.
        timestamp_ntz: Option<PlainType> = 16 optional message,
        /// `string = 11`.
        string: Option<StringType> = 11 optional message,
        /// `year_month_interval = 18`.
        year_month_interval: Option<IntervalType> = 18 optional message,
        /// `day_time_interval = 19`.
        day_time_interval: Option<IntervalType> = 19 optional message,
        /// `array = 20`.
        array: Option<ArrayType> = 20 optional message,
        /// `struct = 21`.
        r#struct: Option<StructType> = 21 optional message,
        /// `map = 22`.
        map: Option<MapType> = 22 optional message,
        /// `time = 28`.
        time: Option<TimeType> = 28 optional message,
    }
}

message! {
    /// `spark.connect.ExecutePlanResponse`: the `response_type` arms read; any other arm is skipped.
    ExecutePlanResponse {
        /// The session id.
        session_id: String = 1 scalar string,
        /// `arrow_batch = 2`.
        arrow_batch: Option<ArrowBatch> = 2 optional message,
        /// `sql_command_result = 5`.
        sql_command_result: Option<SqlCommandResult> = 5 optional message,
        /// The result's schema: sent once, in the result's first response.
        schema: Option<DataType> = 7 optional message,
        /// The operation id.
        operation_id: String = 12 scalar string,
        /// This response's id (the reattach and release position).
        response_id: String = 13 scalar string,
        /// `result_complete = 14`.
        result_complete: Option<ResultComplete> = 14 optional message,
        /// The server's session id.
        server_side_session_id: String = 15 scalar string,
        /// `pipeline_event_result = 21`.
        pipeline_event_result: Option<PipelineEventResult> = 21 optional message,
        /// `pipeline_command_result = 22`.
        pipeline_command_result: Option<PipelineCommandResult> = 22 optional message,
    }
}

impl ExecutePlanResponse {
    /// Its size as read: the bytes of the arms kept (an Arrow batch's data, mostly), about what the engine's retry
    /// buffer counts of it.
    #[must_use]
    pub fn size(&self) -> usize {
        ::prost::Message::encoded_len(self)
    }
}

message! {
    /// `spark.connect.ReattachExecuteRequest`.
    ReattachExecuteRequest {
        /// The session id.
        session_id: String = 1 scalar string,
        /// Who the session is for.
        user_context: Option<UserContext> = 2 optional message,
        /// The operation.
        operation_id: String = 3 scalar string,
        /// The client's name.
        client_type: Option<String> = 4 optional string,
        /// Resume after this response (`None`: from the first one still held).
        last_response_id: Option<String> = 5 optional string,
        /// The server-side id the session must still have.
        client_observed_server_side_session_id: Option<String> = 6 optional string,
    }
}

message! {
    /// `ReleaseExecuteRequest.ReleaseAll`.
    ReleaseAll {}
}

message! {
    /// `ReleaseExecuteRequest.ReleaseUntil`.
    ReleaseUntil {
        /// Release every response up to and including this one.
        response_id: String = 1 scalar string,
    }
}

message! {
    /// `spark.connect.ReleaseExecuteRequest` (`release` arms: one of `release_all`, `release_until`).
    ReleaseExecuteRequest {
        /// The session id.
        session_id: String = 1 scalar string,
        /// Who the session is for.
        user_context: Option<UserContext> = 2 optional message,
        /// The operation.
        operation_id: String = 3 scalar string,
        /// The client's name.
        client_type: Option<String> = 4 optional string,
        /// `release_all = 5`: the operation and every response.
        release_all: Option<ReleaseAll> = 5 optional message,
        /// `release_until = 6`.
        release_until: Option<ReleaseUntil> = 6 optional message,
        /// The server-side id the session must still have.
        client_observed_server_side_session_id: Option<String> = 7 optional string,
    }
}

message! {
    /// `spark.connect.ReleaseExecuteResponse`.
    ReleaseExecuteResponse {
        /// The session id.
        session_id: String = 1 scalar string,
        /// The operation, while the engine still holds it.
        operation_id: Option<String> = 2 optional string,
    }
}

/// `InterruptRequest.InterruptType.INTERRUPT_TYPE_OPERATION_ID`.
pub const INTERRUPT_TYPE_OPERATION_ID: i32 = 3;

message! {
    /// `spark.connect.InterruptRequest` (`interrupt` arm: `operation_id`).
    InterruptRequest {
        /// The session id.
        session_id: String = 1 scalar string,
        /// Who the session is for.
        user_context: Option<UserContext> = 2 optional message,
        /// The client's name.
        client_type: Option<String> = 3 optional string,
        /// [`INTERRUPT_TYPE_OPERATION_ID`].
        interrupt_type: i32 = 4 scalar int32,
        /// `operation_id = 6`.
        operation_id: Option<String> = 6 optional string,
        /// The server-side id the session must still have.
        client_observed_server_side_session_id: Option<String> = 7 optional string,
    }
}

message! {
    /// `spark.connect.InterruptResponse`.
    InterruptResponse {
        /// The session id.
        session_id: String = 1 scalar string,
        /// The operations the interrupt reached (running ones).
        interrupted_ids: Vec<String> = 2 repeated string,
    }
}

message! {
    /// `GetStatusRequest.OperationStatusRequest`.
    OperationStatusRequest {
        /// The operations asked about.
        operation_ids: Vec<String> = 1 repeated string,
    }
}

message! {
    /// `spark.connect.GetStatusRequest`.
    GetStatusRequest {
        /// The session id.
        session_id: String = 1 scalar string,
        /// Who the session is for.
        user_context: Option<UserContext> = 2 optional message,
        /// The client's name.
        client_type: Option<String> = 3 optional string,
        /// The operations asked about.
        operation_status: Option<OperationStatusRequest> = 5 optional message,
        /// The server-side id the session must still have.
        client_observed_server_side_session_id: Option<String> = 4 optional string,
    }
}

message! {
    /// `GetStatusResponse.OperationStatus`.
    OperationStatus {
        /// The operation.
        operation_id: String = 1 scalar string,
        /// Its `OperationState` (the `OPERATION_STATE_*` constants).
        state: i32 = 2 scalar int32,
    }
}

message! {
    /// `spark.connect.GetStatusResponse`.
    GetStatusResponse {
        /// The session id.
        session_id: String = 1 scalar string,
        /// One status per operation asked about.
        operation_statuses: Vec<OperationStatus> = 3 repeated message,
    }
}

message! {
    /// `ConfigRequest.GetOption`.
    ConfigGetOption {
        /// The settings asked for.
        keys: Vec<String> = 1 repeated string,
    }
}

message! {
    /// `ConfigRequest.Operation`: only the arm `get_option`.
    ConfigOperation {
        /// `get_option = 4`.
        get_option: Option<ConfigGetOption> = 4 optional message,
    }
}

message! {
    /// `spark.connect.ConfigRequest`.
    ConfigRequest {
        /// The session id.
        session_id: String = 1 scalar string,
        /// Who the session is for.
        user_context: Option<UserContext> = 2 optional message,
        /// What is asked.
        operation: Option<ConfigOperation> = 3 optional message,
        /// The client's name.
        client_type: Option<String> = 4 optional string,
        /// The server-side id the session must still have.
        client_observed_server_side_session_id: Option<String> = 8 optional string,
    }
}

message! {
    /// `spark.connect.ConfigResponse`: the fields read.
    ConfigResponse {
        /// The session id.
        session_id: String = 1 scalar string,
        /// The server's session id.
        server_side_session_id: String = 4 scalar string,
    }
}

message! {
    /// `spark.connect.ReleaseSessionRequest`.
    ReleaseSessionRequest {
        /// The session id.
        session_id: String = 1 scalar string,
        /// Who the session is for.
        user_context: Option<UserContext> = 2 optional message,
        /// The client's name.
        client_type: Option<String> = 3 optional string,
        /// Whether the id may be used again (never set here).
        allow_reconnect: bool = 4 scalar bool,
    }
}

message! {
    /// `spark.connect.ReleaseSessionResponse`.
    ReleaseSessionResponse {
        /// The session id.
        session_id: String = 1 scalar string,
        /// The server-side id of the session released; empty when the engine had none.
        server_side_session_id: String = 2 scalar string,
    }
}

/// `OperationState.OPERATION_STATE_UNKNOWN`.
pub const OPERATION_STATE_UNKNOWN: i32 = 1;
/// `OperationState.OPERATION_STATE_RUNNING`.
pub const OPERATION_STATE_RUNNING: i32 = 2;
/// `OperationState.OPERATION_STATE_TERMINATING`.
pub const OPERATION_STATE_TERMINATING: i32 = 3;
/// `OperationState.OPERATION_STATE_SUCCEEDED`.
pub const OPERATION_STATE_SUCCEEDED: i32 = 4;
/// `OperationState.OPERATION_STATE_FAILED`.
pub const OPERATION_STATE_FAILED: i32 = 5;
/// `OperationState.OPERATION_STATE_CANCELLED`.
pub const OPERATION_STATE_CANCELLED: i32 = 6;

message! {
    /// `spark.connect.FetchErrorDetailsRequest`: the error's positions, by the `errorId` an error carried.
    FetchErrorDetailsRequest {
        /// The session id.
        session_id: String = 1 scalar string,
        /// Who the session is for.
        user_context: Option<UserContext> = 2 optional message,
        /// The `errorId` of [`ErrorInfo::metadata`].
        error_id: String = 3 scalar string,
        /// The client's name.
        client_type: Option<String> = 4 optional string,
        /// The server-side id the session must still have.
        client_observed_server_side_session_id: Option<String> = 5 optional string,
    }
}

/// `FetchErrorDetailsResponse.QueryContext.ContextType.SQL`.
pub const CONTEXT_TYPE_SQL: i32 = 0;

message! {
    /// `FetchErrorDetailsResponse.QueryContext`: the fields read.
    QueryContext {
        /// What the text is, `VIEW` and the like; empty for the statement itself.
        object_type: String = 1 scalar string,
        /// The error's first byte in the text (0-based UTF-8: the engine's unit).
        start_index: i32 = 3 scalar int32,
        /// Its last byte.
        stop_index: i32 = 4 scalar int32,
        /// [`CONTEXT_TYPE_SQL`] or `DATAFRAME = 1`.
        context_type: i32 = 10 scalar int32,
    }
}

message! {
    /// `FetchErrorDetailsResponse.SparkThrowable`: the fields read.
    SparkThrowable {
        /// The class (`ErrorInfo` leaves it out when the parameters are long).
        error_class: Option<String> = 1 optional string,
        /// Where in the text.
        query_contexts: Vec<QueryContext> = 3 repeated message,
    }
}

message! {
    /// `FetchErrorDetailsResponse.Error`: the field read.
    ErrorDetails {
        /// The Spark part.
        spark_throwable: Option<SparkThrowable> = 5 optional message,
    }
}

message! {
    /// `spark.connect.FetchErrorDetailsResponse`: the fields read.
    FetchErrorDetailsResponse {
        /// Which of `errors` is the one raised.
        root_error_idx: Option<i32> = 1 optional int32,
        /// The error and its causes.
        errors: Vec<ErrorDetails> = 2 repeated message,
    }
}

message! {
    /// `google.protobuf.Any`.
    Any {
        /// `type.googleapis.com/<full name>`.
        type_url: String = 1 scalar string,
        /// The encoded message.
        value: Vec<u8> = 2 scalar bytes,
    }
}

message! {
    /// `google.rpc.Status` (the `grpc-status-details-bin` trailer).
    RpcStatus {
        /// The gRPC code.
        code: i32 = 1 scalar int32,
        /// The message.
        message: String = 2 scalar string,
        /// Details; the engine sends one [`ErrorInfo`].
        details: Vec<Any> = 3 repeated message,
    }
}

/// The `type_url` of a packed [`ErrorInfo`].
pub const ERROR_INFO_TYPE_URL: &str = "type.googleapis.com/google.rpc.ErrorInfo";

message! {
    /// `google.rpc.ErrorInfo`: domain `org.apache.spark`, metadata `errorClass`, `sqlState`, `messageParameters`
    /// (a JSON object) and `errorId` (the engine's `crates/krishiv-connect-server/src/status.rs`).
    ErrorInfo {
        /// The exception class.
        reason: String = 1 scalar string,
        /// `org.apache.spark`.
        domain: String = 2 scalar string,
        /// The error's fields.
        metadata: BTreeMap<String, String> = 3 map string,
    }
}

// The admin service (`krishiv.admin.v1`, the engine's `proto/krishiv/admin/v1/admin.proto`): only the readiness
// probe's, the idle stop's and the limits' calls.

message! {
    /// `krishiv.admin.v1.GetVersionRequest`.
    GetVersionRequest {}
}

message! {
    /// `krishiv.admin.v1.GetVersionResponse`.
    GetVersionResponse {
        /// The engine's version.
        version: String = 1 scalar string,
        /// Grows whenever the admin surface changes; `member_id` is there from [`MEMBER_ID_REVISION`].
        admin_v1_revision: i64 = 2 scalar int64,
        /// True until the first release that ships admin.v1.
        preview: bool = 3 scalar bool,
        /// The member id the server was started with (`krishiv.server.memberId`, engine need CM-E1); empty when
        /// it was given none.
        member_id: String = 4 scalar string,
    }
}

/// The first `admin_v1_revision` whose `GetVersionResponse` carries `member_id` (CM-E1). Revision 5 adds other calls
/// and has no member id.
pub const MEMBER_ID_REVISION: i64 = 6;

/// The `admin_v1_revision` that added the calls of pipelines.
pub const PIPELINES_REVISION: i64 = 5;

message! {
    /// `krishiv.admin.v1.GetReadinessRequest`.
    GetReadinessRequest {}
}

message! {
    /// `krishiv.admin.v1.GetReadinessResponse` (only `ready`: its checks are skipped).
    GetReadinessResponse {
        /// What `/readyz` answers: true for `200`.
        ready: bool = 1 scalar bool,
    }
}

message! {
    /// `krishiv.admin.v1.ListQueriesRequest` (the states default to running and queued).
    ListQueriesRequest {
        /// The most queries in the answer.
        page_size: i32 = 1 scalar int32,
        /// Empty for the first page.
        page_token: String = 2 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.Query`: whose it is, what it is, and the id a cancel names it by.
    AdminQuery {
        /// Its id.
        query_id: String = 1 scalar string,
        /// Its session.
        session_id: String = 2 scalar string,
        /// Whose it is, as [`AdminSession::principal`].
        principal: String = 3 scalar string,
        /// `queued` or `running` for one that is live.
        state: String = 4 scalar string,
        /// `READ`, `WRITE`, `DDL`, `SESSION` or `ADMIN`; empty when the engine has not classified it.
        statement_class: String = 5 scalar string,
        /// Its text, which the engine may have cut. It is as written unless the engine's configuration masks it.
        text: String = 6 scalar string,
        /// When it was submitted.
        submitted: Option<Timestamp> = 7 optional message,
        /// When it started to run.
        started: Option<Timestamp> = 8 optional message,
    }
}

message! {
    /// `krishiv.admin.v1.ListQueriesResponse`.
    ListQueriesResponse {
        /// The queries that run or wait.
        queries: Vec<AdminQuery> = 1 repeated message,
        /// Empty after the last page.
        next_page_token: String = 2 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.ListSessionsRequest` (its filters are not used).
    ListSessionsRequest {
        /// The most sessions in the answer.
        page_size: i32 = 1 scalar int32,
        /// The `next_page_token` of the page before; empty for the first.
        page_token: String = 2 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.GetResourceGroupConfigRequest`.
    GetResourceGroupConfigRequest {}
}

message! {
    /// `krishiv.admin.v1.GetResourceGroupConfigResponse` (its load time is skipped).
    GetResourceGroupConfigResponse {
        /// The document in force, as the engine's canonical JSON; empty without a group file.
        document: String = 1 scalar string,
        /// SHA-256 (hex) of `document`.
        etag: String = 2 scalar string,
        /// The etag of the file as it is on disk; empty when it cannot be read.
        file_etag: String = 4 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.Session`.
    AdminSession {
        /// Its id.
        session_id: String = 1 scalar string,
        /// Whose it is: the act-as user of a statement the platform carried, else the `sub` of the token.
        principal: String = 2 scalar string,
        /// Who opened it for the principal; empty when nobody did.
        delegated_by: String = 3 scalar string,
        /// What the client called itself.
        client_type: String = 4 scalar string,
        /// The protocol it was opened with.
        transport: String = 5 scalar string,
        /// `open`, `closed`, `expired` or `killed`.
        state: String = 6 scalar string,
        /// When it was opened.
        created: Option<Timestamp> = 7 optional message,
        /// When it was last used.
        last_active: Option<Timestamp> = 8 optional message,
        /// Its queries that run now.
        queries_running: i64 = 12 scalar int64,
    }
}

message! {
    /// `google.protobuf.Timestamp`.
    Timestamp {
        /// Seconds since 1970-01-01T00:00:00Z.
        seconds: i64 = 1 scalar int64,
        /// The nanoseconds of the second.
        nanos: i32 = 2 scalar int32,
    }
}

message! {
    /// `krishiv.admin.v1.ListResourceGroupsRequest`.
    ListResourceGroupsRequest {
        /// The most groups of one page; 0 for the engine's own size.
        page_size: i32 = 1 scalar int32,
        /// Where the page starts; empty for the first.
        page_token: String = 2 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.ListResourceGroupsResponse`.
    ListResourceGroupsResponse {
        /// The groups of this page, a parent before its subgroups.
        groups: Vec<ResourceGroup> = 1 repeated message,
        /// The next page's token; empty on the last page.
        next_page_token: String = 2 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.ResourceGroup` (its document's etag and load time are skipped).
    ResourceGroup {
        /// Its dotted path.
        group_id: String = 1 scalar string,
        /// The path of its parent; empty for a root.
        parent_id: String = 2 scalar string,
        /// `active`, or `removed`: left by a reload, still holding queries.
        state: String = 3 scalar string,
        /// `weighted_fair` or `query_priority`.
        scheduling_policy: String = 4 scalar string,
        /// Its share among its siblings.
        scheduling_weight: i32 = 5 scalar int32,
        /// Its priority.
        priority: i32 = 6 scalar int32,
        /// Its workload class.
        workload_class: String = 7 scalar string,
        /// The most queries that run at once.
        hard_concurrency_limit: i32 = 8 scalar int32,
        /// The most queries that wait.
        max_queued: i32 = 9 scalar int32,
        /// The memory above which nothing more starts; absent for no limit.
        soft_memory_limit_bytes: Option<i64> = 10 optional int64,
        /// The most memory of one query; absent for no limit.
        per_query_memory_limit_bytes: Option<i64> = 11 optional int64,
        /// The bytes that may be scanned in one period; absent for no limit.
        scan_quota_bytes: Option<i64> = 12 optional int64,
        /// The length of that period in seconds.
        scan_quota_period_s: Option<i64> = 13 optional int64,
        /// The queries that run in it and below it; absent where the caller may not see them.
        running: Option<i32> = 14 optional int32,
        /// The queries that wait in it and below it.
        queued: Option<i32> = 15 optional int32,
        /// The memory its queries hold.
        memory_reserved_bytes: Option<i64> = 16 optional int64,
        /// The bytes scanned in the current period.
        scan_bytes_in_window: Option<i64> = 17 optional int64,
        /// When the current period ends.
        scan_window_resets_at: Option<Timestamp> = 18 optional message,
    }
}

message! {
    /// `krishiv.admin.v1.ReplaceResourceGroupConfigRequest`.
    ReplaceResourceGroupConfigRequest {
        /// The new document.
        document: String = 1 scalar string,
        /// The etag the caller read.
        etag: String = 2 scalar string,
        /// The idempotency key.
        request_id: String = 3 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.ListSessionsResponse`.
    ListSessionsResponse {
        /// The sessions of this page.
        sessions: Vec<AdminSession> = 1 repeated message,
        /// The next page's token; empty on the last page.
        next_page_token: String = 2 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.KillSessionRequest`.
    KillSessionRequest {
        /// The session.
        session_id: String = 1 scalar string,
        /// Names the call in the engine's own records.
        request_id: String = 2 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.KillSessionResponse`.
    KillSessionResponse {
        /// How many of its queries were cancelled.
        queries_cancelled: i64 = 1 scalar int64,
    }
}

message! {
    /// `krishiv.admin.v1.ReplaceResourceGroupConfigResponse` (its load time is skipped).
    ReplaceResourceGroupConfigResponse {
        /// The etag of the document now in force.
        etag: String = 1 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.PipelineMemberRun`: one dataset in a run of a pipeline.
    PipelineMemberRun {
        /// The dataset's name.
        member: String = 1 scalar string,
        /// The engine's word for its state.
        status: String = 2 scalar string,
        /// The id of its refresh; empty before it starts.
        refresh_id: String = 3 scalar string,
        /// The class of its error; empty without one.
        error_class: String = 4 scalar string,
        /// Whether it was left out because one that it reads failed.
        downstream: bool = 5 scalar bool,
        /// How it was refreshed: `initial`, `incremental` or `full`; empty before that is known, and from an
        /// engine that does not send it.
        refresh_kind: String = 6 scalar string,
        /// Why in that way, as the engine's codes, the main one first.
        refresh_reasons: Vec<String> = 7 repeated string,
    }
}

message! {
    /// `krishiv.admin.v1.PipelineRun`: one recorded run of a pipeline.
    PipelineRun {
        /// The run.
        run_id: String = 1 scalar string,
        /// Its pipeline.
        pipeline_id: String = 2 scalar string,
        /// The version of the definition it carries out.
        version: i64 = 3 scalar int64,
        /// What started it: `manual`, `schedule`, `admin`, ….
        trigger: String = 4 scalar string,
        /// Who started it.
        triggered_by: String = 5 scalar string,
        /// The principal it runs as.
        run_as: String = 6 scalar string,
        /// When it started.
        started: Option<Timestamp> = 7 optional message,
        /// When it ended; absent while it has not.
        ended: Option<Timestamp> = 8 optional message,
        /// `queued`, `running`, `succeeded`, `failed` or `cancelled`.
        status: String = 9 scalar string,
        /// The class of its error; empty without one.
        error_class: String = 10 scalar string,
        /// The SQLSTATE of its error; empty without one.
        sql_state: String = 11 scalar string,
        /// Its datasets.
        members: Vec<PipelineMemberRun> = 13 repeated message,
    }
}

message! {
    /// `krishiv.admin.v1.Pipeline` (only what this client reads).
    Pipeline {
        /// The pipeline.
        pipeline_id: String = 1 scalar string,
        /// `active`, `paused` or `stopped`.
        state: String = 5 scalar string,
        /// Whether it was transferred and its new owner has not resumed it.
        awaiting_owner: bool = 6 scalar bool,
        /// The version of the definition in force.
        version: i64 = 7 scalar int64,
    }
}

message! {
    /// `krishiv.admin.v1.GetPipelineRequest`.
    GetPipelineRequest {
        /// The pipeline.
        pipeline_id: String = 1 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.GetPipelineResponse`.
    GetPipelineResponse {
        /// The pipeline.
        pipeline: Option<Pipeline> = 1 optional message,
    }
}

message! {
    /// `krishiv.admin.v1.ListPipelineRunsRequest`.
    ListPipelineRunsRequest {
        /// The pipeline.
        pipeline_id: String = 1 scalar string,
        /// The most runs of one page.
        page_size: i32 = 2 scalar int32,
        /// The page; empty for the first.
        page_token: String = 3 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.ListPipelineRunsResponse`.
    ListPipelineRunsResponse {
        /// The runs of this page, newest first.
        runs: Vec<PipelineRun> = 1 repeated message,
        /// The next page's token; empty on the last page.
        next_page_token: String = 2 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.GetPipelineRunRequest`.
    GetPipelineRunRequest {
        /// The pipeline.
        pipeline_id: String = 1 scalar string,
        /// The run.
        run_id: String = 2 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.GetPipelineRunResponse`.
    GetPipelineRunResponse {
        /// The run.
        run: Option<PipelineRun> = 1 optional message,
    }
}

message! {
    /// `krishiv.admin.v1.RunPipelineRequest`.
    RunPipelineRequest {
        /// The pipeline.
        pipeline_id: String = 1 scalar string,
        /// Refreshes only these datasets and the ones that read them; empty for all.
        refresh: Vec<String> = 2 repeated string,
        /// Computes these again from nothing.
        full_refresh: Vec<String> = 3 repeated string,
        /// Computes every dataset again from nothing; not together with a selection.
        full_refresh_all: bool = 4 scalar bool,
        /// Names the call in the engine's own records.
        request_id: String = 5 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.RunPipelineResponse`.
    RunPipelineResponse {
        /// The run it queued.
        run_id: String = 1 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.StopPipelineRequest`; `ResumePipelineRequest` has the same fields.
    PipelineStateRequest {
        /// The pipeline.
        pipeline_id: String = 1 scalar string,
        /// Names the call in the engine's own records.
        request_id: String = 2 scalar string,
    }
}

message! {
    /// `krishiv.admin.v1.StopPipelineResponse`; `ResumePipelineResponse` has the same field.
    PipelineStateResponse {
        /// The pipeline as it is now.
        pipeline: Option<Pipeline> = 1 optional message,
    }
}

message! {
    /// `arrow.flight.protocol.FlightDescriptor` of a command.
    FlightDescriptor {
        /// `DescriptorType`: 2 is `CMD`.
        r#type: i32 = 1 scalar int32,
        /// The command: an `Any`.
        cmd: Vec<u8> = 2 scalar bytes,
    }
}

message! {
    /// `arrow.flight.protocol.sql.CommandStatementQuery`.
    CommandStatementQuery {
        /// The statement.
        query: String = 1 scalar string,
    }
}

message! {
    /// `arrow.flight.protocol.Ticket`.
    Ticket {
        /// Opaque to the client.
        ticket: Vec<u8> = 1 scalar bytes,
    }
}

message! {
    /// `arrow.flight.protocol.FlightEndpoint`; its locations are not read (the engine names none).
    FlightEndpoint {
        /// What `DoGet` takes.
        ticket: Option<Ticket> = 1 optional message,
    }
}

message! {
    /// `arrow.flight.protocol.FlightInfo`.
    FlightInfo {
        /// Where the result is read.
        endpoint: Vec<FlightEndpoint> = 3 repeated message,
    }
}

message! {
    /// `arrow.flight.protocol.FlightData`: one Arrow IPC message.
    FlightData {
        /// The message's header (the IPC `Message` flatbuffer).
        data_header: Vec<u8> = 2 scalar bytes,
        /// Its body.
        data_body: Vec<u8> = 1000 scalar bytes,
    }
}

#[cfg(test)]
mod tests {
    use prost::Message as _;

    use super::*;

    /// The bytes of a message the engine's generated code would write, checked field by field.
    #[test]
    fn fields_go_out_under_their_tags_and_come_back() -> Result<(), prost::DecodeError> {
        let request = ExecutePlanRequest {
            session_id: "s".into(),
            user_context: Some(UserContext {
                user_id: "u".into(),
                user_name: String::new(),
            }),
            plan: Some(Plan {
                root: Some(Relation {
                    sql: Some(Sql {
                        query: "SELECT 1".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                command: None,
            }),
            client_type: Some("c".into()),
            request_options: vec![RequestOption {
                reattach_options: Some(ReattachOptions { reattachable: true }),
            }],
            operation_id: Some("o".into()),
            tags: vec!["t=1".into()],
            client_observed_server_side_session_id: Some("e".into()),
        };
        let bytes = request.encode_to_vec();
        // session_id = 1 (0x0a), user_context = 2 (0x12) holding user_id = 1, and no empty user_name.
        assert_eq!(&bytes[..7], &[0x0a, 1, b's', 0x12, 3, 0x0a, 1]);
        assert_eq!(ExecutePlanRequest::decode(bytes.as_slice())?, request);
        // plan = 3 { root = 1 { sql = 10 (0x52) { query = 1 } } }.
        let plan = Plan {
            root: Some(Relation {
                sql: Some(Sql {
                    query: "x".into(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            command: None,
        }
        .encode_to_vec();
        assert_eq!(plan, vec![0x0a, 5, 0x52, 3, 0x0a, 1, b'x']);
        Ok(())
    }

    #[test]
    fn a_command_goes_out_with_its_arguments_by_name() -> Result<(), prost::DecodeError> {
        let value = Expression {
            literal: Some(Literal {
                string: Some("v".into()),
                ..Default::default()
            }),
            ..Expression::default()
        };
        let plan = Plan {
            root: None,
            command: Some(Command {
                write_operation_v2: None,
                pipeline_command: None,
                sql_command: Some(SqlCommand {
                    input: Some(Relation {
                        sql: Some(Sql {
                            query: "x".into(),
                            named_arguments: vec![NamedArgument {
                                key: "k".into(),
                                value: Some(value),
                            }],
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                }),
            }),
        };
        // command = 2 { sql_command = 5 { input = 6 { sql = 10 { query = 1, named_arguments = 4 { key = 1,
        // value = 2 { literal = 1 { string = 13 } } } } } } }.
        let bytes = [
            0x12, 21, 0x2a, 19, 0x32, 17, 0x52, 15, 0x0a, 1, b'x', 0x22, 10, 0x0a, 1, b'k', 0x12,
            5, 0x0a, 3, 0x6a, 1, b'v',
        ];
        assert_eq!(plan.encode_to_vec(), bytes);
        assert_eq!(Plan::decode(&bytes[..])?, plan);
        Ok(())
    }

    #[test]
    fn a_pipeline_command_and_its_answer_have_the_engines_tags() -> Result<(), prost::DecodeError> {
        let plan = Plan {
            root: None,
            command: Some(Command {
                pipeline_command: Some(PipelineCommand {
                    start_run: Some(StartRun {
                        dataflow_graph_id: Some("g".into()),
                        dry: Some(true),
                        storage: None,
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }),
        };
        // command = 2 { pipeline_command = 19 { start_run = 5 { dataflow_graph_id = 1, dry = 5 } } }.
        let bytes = [0x12, 10, 0x9a, 1, 7, 0x2a, 5, 0x0a, 1, b'g', 0x28, 1];
        assert_eq!(plan.encode_to_vec(), bytes);
        // pipeline_command_result = 22 { create_dataflow_graph_result = 1 { dataflow_graph_id = 1 } }.
        let answer = ExecutePlanResponse::decode(&[0xb2u8, 1, 5, 0x0a, 3, 0x0a, 1, b'g'][..])?;
        let graph = answer
            .pipeline_command_result
            .and_then(|r| r.create_dataflow_graph_result)
            .and_then(|r| r.dataflow_graph_id);
        assert_eq!(graph.as_deref(), Some("g"));
        // pipeline_event_result = 21 { event = 1 { message = 2 } }.
        let said = ExecutePlanResponse::decode(&[0xaau8, 1, 5, 0x0a, 3, 0x12, 1, b'm'][..])?;
        let message = said
            .pipeline_event_result
            .and_then(|r| r.event)
            .and_then(|e| e.message);
        assert_eq!(message.as_deref(), Some("m"));
        Ok(())
    }

    #[test]
    fn an_empty_arm_is_sent_and_an_unknown_arm_is_skipped() -> Result<(), prost::DecodeError> {
        let done = ExecutePlanResponse {
            result_complete: Some(ResultComplete {}),
            ..Default::default()
        };
        assert_eq!(done.encode_to_vec(), vec![0x72, 0]);
        assert_eq!(ExecutePlanResponse::decode(&[0x72u8, 0][..])?, done);
        // metrics = 4 (0x22, empty) and response_id = 13 (0x6a): the arm is skipped, the id read.
        let other = ExecutePlanResponse::decode(&[0x22u8, 0, 0x6a, 1, b'r'][..])?;
        assert_eq!(
            other,
            ExecutePlanResponse {
                response_id: "r".into(),
                ..Default::default()
            }
        );
        let mut metadata = BTreeMap::new();
        metadata.insert("errorClass".to_owned(), "X".to_owned());
        let info = ErrorInfo {
            reason: String::new(),
            domain: "d".into(),
            metadata,
        };
        assert_eq!(ErrorInfo::decode(info.encode_to_vec().as_slice())?, info);
        let mut cleared = info;
        cleared.clear();
        assert_eq!(cleared, ErrorInfo::default());
        assert_eq!(
            FetchErrorDetailsResponse::decode(&[0x08u8, 0][..])?.root_error_idx,
            Some(0)
        );
        Ok(())
    }

    #[test]
    fn a_parameter_is_a_map_entry_and_a_oneof_arm_is_sent_at_its_default()
    -> Result<(), prost::DecodeError> {
        let long_zero = Expression {
            literal: Some(Literal {
                long: Some(0),
                ..Default::default()
            }),
            ..Expression::default()
        };
        let named = Sql {
            query: "q".into(),
            named_arguments: vec![NamedArgument {
                key: "a".into(),
                value: Some(long_zero.clone()),
            }],
            pos_arguments: Vec::new(),
        };
        // query = 1; named_arguments = 4: the entry {key = 1 "a", value = 2 {literal = 1 {long = 7: 0}}}.
        let bytes = vec![
            0x0a, 1, b'q', 0x22, 9, 0x0a, 1, b'a', 0x12, 4, 0x0a, 2, 0x38, 0,
        ];
        assert_eq!(named.encode_to_vec(), bytes);
        assert_eq!(Sql::decode(bytes.as_slice())?, named);
        // pos_arguments = 5.
        let positional = Sql {
            query: "q".into(),
            named_arguments: Vec::new(),
            pos_arguments: vec![long_zero],
        };
        assert_eq!(
            positional.encode_to_vec(),
            vec![0x0a, 1, b'q', 0x2a, 4, 0x0a, 2, 0x38, 0]
        );
        // A false boolean, an empty string and an array of nothing are sent too: an arm is present when set.
        for (literal, bytes) in [
            (
                Literal {
                    boolean: Some(false),
                    ..Default::default()
                },
                vec![0x18, 0],
            ),
            (
                Literal {
                    string: Some(String::new()),
                    ..Default::default()
                },
                vec![0x6a, 0],
            ),
            (
                Literal {
                    array: Some(LiteralArray::default()),
                    ..Default::default()
                },
                vec![0xb2, 0x01, 0],
            ),
        ] {
            assert_eq!(literal.encode_to_vec(), bytes);
            assert_eq!(Literal::decode(bytes.as_slice())?, literal);
        }
        Ok(())
    }

    /// The engine's numbers: `refresh_kind` is 6 and `refresh_reasons` is 7.
    #[test]
    fn a_member_run_tells_how_and_why_it_was_refreshed() -> Result<(), prost::DecodeError> {
        let run = PipelineMemberRun {
            member: "m".into(),
            refresh_kind: "full".into(),
            refresh_reasons: vec!["a".into(), "b".into()],
            ..Default::default()
        };
        let bytes = b"\x0a\x01m\x32\x04full\x3a\x01a\x3a\x01b";
        assert_eq!(run.encode_to_vec(), bytes);
        assert_eq!(PipelineMemberRun::decode(&bytes[..])?, run);
        Ok(())
    }
}
