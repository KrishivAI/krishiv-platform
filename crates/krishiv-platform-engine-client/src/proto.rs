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
/// string), `keyed` (string to the module's type).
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
    (encode keyed $m:ident, $tag:literal, $v:expr, $buf:ident) => {
        ::prost::encoding::btree_map::encode(
            ::prost::encoding::string::encode,
            ::prost::encoding::string::encoded_len,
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
    (merge keyed $m:ident, $wt:ident, $v:expr, $buf:ident, $ctx:ident) => {{
        ::prost::encoding::check_wire_type(::prost::encoding::WireType::LengthDelimited, $wt)?;
        ::prost::encoding::btree_map::merge(
            ::prost::encoding::string::merge,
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
    (len keyed $m:ident, $tag:literal, $v:expr) => {
        ::prost::encoding::btree_map::encoded_len(
            ::prost::encoding::string::encoded_len,
            ::prost::encoding::$m::encoded_len,
            $tag,
            $v,
        )
    };
}

/// A message struct and its `prost::Message` impl: each field `name: Type = tag kind module`, `module` one of
/// `prost::encoding`'s (`string`, `bool`, `int32`, `int64`, `bytes`, `message`).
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
    /// `Expression.Literal`: only a string.
    Literal {
        /// `string = 13`.
        string: Option<String> = 13 optional string,
    }
}

message! {
    /// `spark.connect.Expression`: only the arm `literal`.
    Expression {
        /// `literal = 1`.
        literal: Option<Literal> = 1 optional message,
    }
}

message! {
    /// `spark.connect.SQL`: the text and its named arguments.
    Sql {
        /// The statement text.
        query: String = 1 scalar string,
        /// The values of its `:name` markers, by name.
        named_arguments: BTreeMap<String, Expression> = 4 keyed message,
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
    /// `spark.connect.Relation`: the `rel_type` arms `sql` and `catalog`.
    Relation {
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
    /// `spark.connect.Command`: only the arm `sql_command`.
    Command {
        /// `sql_command = 5`.
        sql_command: Option<SqlCommand> = 5 optional message,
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
    /// `spark.connect.DataType` (`types.proto`): only the arms whose Spark type says more than its Arrow type
    /// (collation, interval fields, a time's precision) and the nested arms that can hold them; any other arm is
    /// skipped, and the type is then read from the Arrow schema alone.
    DataType {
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
// probe's and the idle stop's calls.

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

/// The first `admin_v1_revision` whose `GetVersionResponse` carries `member_id` (CM-E1).
pub const MEMBER_ID_REVISION: i64 = 5;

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
    /// `krishiv.admin.v1.ListQueriesRequest` (only the page size: the states default to running and queued).
    ListQueriesRequest {
        /// The most queries in the answer.
        page_size: i32 = 1 scalar int32,
    }
}

message! {
    /// `krishiv.admin.v1.Query`, read only to be counted: its fields are skipped.
    AdminQuery {}
}

message! {
    /// `krishiv.admin.v1.ListQueriesResponse` (only `queries`).
    ListQueriesResponse {
        /// The queries that run or wait.
        queries: Vec<AdminQuery> = 1 repeated message,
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
            }),
        };
        let plan = Plan {
            root: None,
            command: Some(Command {
                sql_command: Some(SqlCommand {
                    input: Some(Relation {
                        sql: Some(Sql {
                            query: "x".into(),
                            named_arguments: BTreeMap::from([("k".to_owned(), value)]),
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
}
