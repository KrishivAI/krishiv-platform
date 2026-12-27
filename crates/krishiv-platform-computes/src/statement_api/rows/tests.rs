// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

use std::sync::Arc;

use arrow_array::builder::{Int32Builder, MapBuilder, StringBuilder};
use arrow_array::types::Int64Type;
use arrow_array::{
    Array, ArrayRef, BinaryArray, BooleanArray, Date32Array, Decimal128Array, Float32Array,
    Float64Array, Int32Array, Int64Array, ListArray, RecordBatch, StringArray, StructArray,
    Time64MicrosecondArray, TimestampMicrosecondArray,
};
use arrow_schema::{DataType, Field, Schema};
use serde_json::{Value, json};

use arrow_array::types::IntervalMonthDayNano;
use krishiv_platform_engine_client::proto;

use super::{Batch, ResultTypes, RowError, Shown, fixed_offset};

fn decode(ipc: &[u8]) -> Result<Batch, RowError> {
    super::decode(ipc, None)
}

fn top(a: &dyn Array, s: &Shown) -> Result<Value, RowError> {
    super::top_value(a, 0, None, s)
}

fn ipc(columns: Vec<(&str, ArrayRef)>) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let schema = Arc::new(Schema::new(
        columns
            .iter()
            .map(|(n, a)| Field::new(*n, a.data_type().clone(), true))
            .collect::<Vec<_>>(),
    ));
    let batch = RecordBatch::try_new(
        Arc::clone(&schema),
        columns.into_iter().map(|(_, a)| a).collect(),
    )?;
    let mut out = Vec::new();
    let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut out, &schema)?;
    writer.write(&batch)?;
    writer.finish()?;
    drop(writer);
    Ok(out)
}

fn one(a: ArrayRef) -> Result<(String, Vec<Value>), Box<dyn std::error::Error>> {
    let b = decode(&ipc(vec![("c", a)])?)?;
    let name = b
        .columns
        .first()
        .map(|c| c.type_name.clone())
        .unwrap_or_default();
    let values = (0..b.len())
        .map(|k| {
            b.row(k)
                .unwrap_or_else(|| Err(RowError::Broken("no row".into())))
                .map(|(mut r, _)| r.remove(0))
        })
        .collect::<Result<Vec<_>, RowError>>()?;
    Ok((name, values))
}

#[test]
fn scalars_are_spark_strings_where_json_would_lose_them() -> Result<(), Box<dyn std::error::Error>>
{
    let cases: Vec<(ArrayRef, &str, Vec<Value>)> = vec![
        (
            Arc::new(Int64Array::from(vec![Some(i64::MAX), None])),
            "bigint",
            vec![json!("9223372036854775807"), Value::Null],
        ),
        (
            Arc::new(Decimal128Array::from(vec![150, -5]).with_precision_and_scale(10, 2)?),
            "decimal(10,2)",
            vec![json!("1.50"), json!("-0.05")],
        ),
        (
            Arc::new(Float64Array::from(vec![1.5, f64::NAN, f64::NEG_INFINITY])),
            "double",
            vec![json!(1.5), json!("NaN"), json!("-Infinity")],
        ),
        (
            Arc::new(Float32Array::from(vec![0.1f32])),
            "float",
            vec![json!(0.1)],
        ),
        (
            Arc::new(BooleanArray::from(vec![true])),
            "boolean",
            vec![json!(true)],
        ),
        (
            Arc::new(BinaryArray::from_vec(vec![b"hi"])),
            "binary",
            vec![json!("aGk=")],
        ),
        (
            Arc::new(Date32Array::from(vec![0, 19_723, -1])),
            "date",
            vec![
                json!("1970-01-01"),
                json!("2024-01-01"),
                json!("1969-12-31"),
            ],
        ),
        (
            Arc::new(Time64MicrosecondArray::from(vec![3_723_500_000])),
            "time(6)",
            vec![json!("01:02:03.5")],
        ),
    ];
    for (array, type_name, values) in cases {
        assert_eq!(one(array)?, (type_name.to_owned(), values));
    }
    Ok(())
}

#[test]
fn timestamps_are_shown_in_their_zone_and_an_unknown_zone_in_utc_with_z()
-> Result<(), Box<dyn std::error::Error>> {
    // 2024-01-01 00:00:00.120000 UTC
    let v = 1_704_067_200_120_000;
    let at = |tz: Option<&str>| -> ArrayRef {
        Arc::new(TimestampMicrosecondArray::from(vec![v]).with_timezone_opt(tz))
    };
    assert_eq!(
        one(at(None))?,
        (
            "timestamp_ntz".into(),
            vec![json!("2024-01-01 00:00:00.12")]
        )
    );
    assert_eq!(
        one(at(Some("+05:30")))?,
        ("timestamp".into(), vec![json!("2024-01-01 05:30:00.12")])
    );
    assert_eq!(
        one(at(Some("Asia/Kolkata")))?.1,
        vec![json!("2024-01-01 05:30:00.12")],
        "an IANA name: the system's zoneinfo first, the bundled database where the image has none"
    );
    assert_eq!(
        one(at(Some("America/Los_Angeles")))?.1,
        vec![json!("2023-12-31 16:00:00.12")]
    );
    assert_eq!(
        one(at(Some("-0100")))?.1,
        vec![json!("2023-12-31 23:00:00.12")]
    );
    assert_eq!(
        one(at(Some("Not/AZone")))?.1,
        vec![json!("2024-01-01 00:00:00.12Z")]
    );
    // As Java's `ZoneId` reads offsets, alone or after `UTC`, `GMT` or `UT`.
    let offset = |s: i32| jiff::tz::Offset::from_seconds(s).ok();
    for (name, seconds) in [
        ("+05", 5 * 3600),
        ("+5", 5 * 3600),
        ("-0100", -3600),
        ("GMT+8", 8 * 3600),
        ("UTC+05:30", 5 * 3600 + 30 * 60),
        ("UT-03", -3 * 3600),
        ("+18:00", 18 * 3600),
    ] {
        assert_eq!(fixed_offset(name), offset(seconds), "{name}");
    }
    for bad in [
        "05:00",
        // Not ASCII: byte 2 inside a character, never sliced there.
        "+1é0",
        "GMT+é",
        "+05:3",
        "+ab",
        "+19",
        "+05:60",
        "GMT",
        "+123",
        "+05:30:00",
        "GMT8",
        "",
    ] {
        assert_eq!(fixed_offset(bad), None, "{bad}");
    }
    assert_eq!(
        one(at(Some("GMT+8")))?.1,
        vec![json!("2024-01-01 08:00:00.12")]
    );
    Ok(())
}

#[test]
fn nested_values_are_json_text_with_numbers_inside() -> Result<(), Box<dyn std::error::Error>> {
    let list: ArrayRef = Arc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(vec![
        Some(vec![Some(1), None]),
        None,
    ]));
    assert_eq!(
        one(list)?,
        ("array<bigint>".into(), vec![json!("[1,null]"), Value::Null])
    );
    let strukt: ArrayRef = Arc::new(StructArray::from(vec![
        (
            Arc::new(Field::new("a", DataType::Utf8, true)),
            Arc::new(StringArray::from(vec!["x"])) as ArrayRef,
        ),
        (
            Arc::new(Field::new("b", DataType::Int64, true)),
            Arc::new(Int64Array::from(vec![7])) as ArrayRef,
        ),
    ]));
    assert_eq!(
        one(strukt)?,
        (
            "struct<a:string,b:bigint>".into(),
            vec![json!(r#"{"a":"x","b":7}"#)]
        )
    );
    let mut map = MapBuilder::new(None, StringBuilder::new(), Int32Builder::new());
    map.keys().append_value("k");
    map.values().append_value(1);
    map.append(true)?;
    assert_eq!(
        one(Arc::new(map.finish()))?,
        ("map<string,int>".into(), vec![json!(r#"{"k":1}"#)])
    );
    Ok(())
}

#[test]
fn a_row_carries_its_json_size_and_an_unshown_type_is_named()
-> Result<(), Box<dyn std::error::Error>> {
    let b = decode(&ipc(vec![(
        "s",
        Arc::new(StringArray::from(vec!["abc"])) as ArrayRef,
    )])?)?;
    assert_eq!(b.len(), 1);
    assert_eq!(b.row(0), Some(Ok((vec![json!("abc")], 7))), r#"["abc"]"#);
    assert_eq!(b.row(1), None);
    let day_time: ArrayRef = Arc::new(arrow_array::IntervalDayTimeArray::from(vec![
        arrow_array::types::IntervalDayTime::new(1, 2),
    ]));
    let e = decode(&ipc(vec![("i", day_time)])?).err();
    assert!(
        matches!(&e, Some(RowError::NotShown(m)) if m.contains("Interval(DayTime)")),
        "{e:?}"
    );
    assert!(matches!(decode(b"nope").err(), Some(RowError::Broken(_))));
    Ok(())
}

#[test]
fn every_shown_type_has_its_spark_name_and_value() -> Result<(), Box<dyn std::error::Error>> {
    use arrow_array::ArrowPrimitiveType;
    use arrow_array::types::Int32Type;
    use arrow_array::types::{Decimal256Type, Float16Type, UInt64Type};
    use arrow_array::{
        BinaryViewArray, Date64Array, Decimal32Array, Decimal64Array, Decimal256Array,
        FixedSizeBinaryArray, FixedSizeListArray, Float16Array, Int8Array, Int16Array, Int32Array,
        LargeBinaryArray, LargeListArray, LargeStringArray, NullArray, StringViewArray,
        Time32MillisecondArray, Time32SecondArray, Time64NanosecondArray,
        TimestampMillisecondArray, TimestampNanosecondArray, TimestampSecondArray, UInt8Array,
        UInt16Array, UInt32Array, UInt64Array,
    };
    type F16 = <Float16Type as ArrowPrimitiveType>::Native;
    type I256 = <Decimal256Type as ArrowPrimitiveType>::Native;
    let cases: Vec<(ArrayRef, &str, Vec<Value>)> = vec![
        (Arc::new(NullArray::new(1)), "void", vec![Value::Null]),
        (
            Arc::new(Int8Array::from(vec![-8])),
            "tinyint",
            vec![json!(-8)],
        ),
        (
            Arc::new(Int16Array::from(vec![-16])),
            "smallint",
            vec![json!(-16)],
        ),
        (
            Arc::new(UInt8Array::from(vec![255])),
            "smallint",
            vec![json!(255)],
        ),
        (
            Arc::new(Int32Array::from(vec![-32])),
            "int",
            vec![json!(-32)],
        ),
        (
            Arc::new(UInt16Array::from(vec![65_535])),
            "int",
            vec![json!(65_535)],
        ),
        (
            Arc::new(UInt32Array::from(vec![u32::MAX])),
            "bigint",
            vec![json!("4294967295")],
        ),
        (
            Arc::new(UInt64Array::from(vec![u64::MAX])),
            "decimal(20,0)",
            vec![json!("18446744073709551615")],
        ),
        (
            Arc::new(Float16Array::from(vec![F16::from_f32(1.5)])),
            "float",
            vec![json!(1.5)],
        ),
        (
            Arc::new(Float32Array::from(vec![f32::NAN, f32::INFINITY])),
            "float",
            vec![json!("NaN"), json!("Infinity")],
        ),
        (
            Arc::new(Decimal32Array::from(vec![123]).with_precision_and_scale(5, 1)?),
            "decimal(5,1)",
            vec![json!("12.3")],
        ),
        (
            Arc::new(Decimal64Array::from(vec![-123]).with_precision_and_scale(12, 3)?),
            "decimal(12,3)",
            vec![json!("-0.123")],
        ),
        (
            Arc::new(
                Decimal256Array::from(vec![I256::from_i128(7)]).with_precision_and_scale(40, 0)?,
            ),
            "decimal(40,0)",
            vec![json!("7")],
        ),
        (
            Arc::new(LargeStringArray::from(vec!["l"])),
            "string",
            vec![json!("l")],
        ),
        (
            Arc::new(StringViewArray::from(vec!["v"])),
            "string",
            vec![json!("v")],
        ),
        (
            Arc::new(LargeBinaryArray::from_vec(vec![b"hi"])),
            "binary",
            vec![json!("aGk=")],
        ),
        (
            Arc::new(BinaryViewArray::from_iter_values([b"hi"])),
            "binary",
            vec![json!("aGk=")],
        ),
        (
            Arc::new(FixedSizeBinaryArray::try_from_iter([b"hi"].into_iter())?),
            "binary",
            vec![json!("aGk=")],
        ),
        (
            Arc::new(Date64Array::from(vec![86_400_000])),
            "date",
            vec![json!("1970-01-02")],
        ),
        (
            Arc::new(TimestampSecondArray::from(vec![1])),
            "timestamp_ntz",
            vec![json!("1970-01-01 00:00:01")],
        ),
        (
            Arc::new(TimestampMillisecondArray::from(vec![1])),
            "timestamp_ntz",
            vec![json!("1970-01-01 00:00:00.001")],
        ),
        (
            Arc::new(TimestampNanosecondArray::from(vec![1]).with_timezone("UTC")),
            "timestamp",
            vec![json!("1970-01-01 00:00:00.000000001")],
        ),
        (
            Arc::new(Time32SecondArray::from(vec![61])),
            "time(6)",
            vec![json!("00:01:01")],
        ),
        (
            Arc::new(Time32MillisecondArray::from(vec![61_250])),
            "time(6)",
            vec![json!("00:01:01.25")],
        ),
        (
            // The engine's `time(p)` is nanoseconds; Spark names it `time(6)` without the schema.
            Arc::new(Time64NanosecondArray::from(vec![1_000])),
            "time(6)",
            vec![json!("00:00:00.000001")],
        ),
        (
            Arc::new(LargeListArray::from_iter_primitive::<Int32Type, _, _>(
                vec![Some(vec![Some(1)])],
            )),
            "array<int>",
            vec![json!("[1]")],
        ),
        (
            Arc::new(FixedSizeListArray::from_iter_primitive::<UInt64Type, _, _>(
                vec![Some(vec![Some(u64::MAX), Some(2)])],
                2,
            )),
            "array<decimal(20,0)>",
            vec![json!("[18446744073709551615,2]")],
        ),
    ];
    for (array, type_name, values) in cases {
        let t = array.data_type().clone();
        assert_eq!(one(array)?, (type_name.to_owned(), values), "{t}");
    }
    Ok(())
}

#[test]
fn values_outside_the_shown_range_and_unshown_types_are_named_never_shown() {
    use arrow_array::types::Int32Type;
    use arrow_array::{
        Date64Array, DictionaryArray, ListViewArray, Time64MicrosecondArray, TimestampSecondArray,
    };
    let err = |a: ArrayRef| {
        top(a.as_ref(), &Shown::Arrow)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };
    assert!(err(Arc::new(Date32Array::from(vec![i32::MAX]))).contains("date"));
    assert!(err(Arc::new(Date64Array::from(vec![i64::MAX]))).contains("date"));
    assert!(err(Arc::new(TimestampSecondArray::from(vec![i64::MAX]))).contains("timestamp"));
    assert!(err(Arc::new(Time64MicrosecondArray::from(vec![-1]))).contains("one day"));
    assert!(err(Arc::new(Time64MicrosecondArray::from(vec![86_400_000_000]))).contains("one day"));
    let view: ArrayRef = Arc::new(ListViewArray::from_iter_primitive::<Int32Type, _, _>(vec![
        Some(vec![Some(1)]),
    ]));
    assert!(err(Arc::clone(&view)).contains("ListView"));
    assert!(
        super::type_name(view.data_type(), &Shown::Arrow)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
            .contains("ListView")
    );
    let dict: DictionaryArray<Int32Type> = vec!["a"].into_iter().collect();
    assert!(
        super::type_name(Array::data_type(&dict), &Shown::Arrow)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
            .contains("encoded")
    );
    let not_entries = Arc::new(Field::new("e", DataType::Int32, false));
    assert!(
        super::type_name(&DataType::Map(not_entries, false), &Shown::Arrow)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
            .contains("not a key and a value")
    );
}

#[test]
fn a_map_keeps_non_string_keys_as_their_text_and_zones_apply_inside_nested_values()
-> Result<(), Box<dyn std::error::Error>> {
    use arrow_array::builder::{Int64Builder, TimestampMicrosecondBuilder};
    let mut map = MapBuilder::new(
        None,
        Int64Builder::new(),
        TimestampMicrosecondBuilder::new().with_timezone("+01:00"),
    );
    map.keys().append_value(5);
    map.values().append_value(0);
    map.append(true)?;
    assert_eq!(
        one(Arc::new(map.finish()))?,
        (
            "map<bigint,timestamp>".into(),
            vec![json!(r#"{"5":"1970-01-01 01:00:00"}"#)]
        )
    );
    Ok(())
}

#[test]
fn struct_fields_and_map_entries_keep_their_order_and_equal_names()
-> Result<(), Box<dyn std::error::Error>> {
    let field = |n: &str| Arc::new(Field::new(n, DataType::Int32, true));
    let ints = |v: i32| Arc::new(Int32Array::from(vec![v])) as ArrayRef;
    let strukt: ArrayRef = Arc::new(StructArray::from(vec![
        (field("b"), ints(1)),
        (field("a"), ints(2)),
        (field("a"), ints(3)),
    ]));
    assert_eq!(
        one(strukt)?,
        (
            "struct<b:int,a:int,a:int>".into(),
            vec![json!(r#"{"b":1,"a":2,"a":3}"#)]
        )
    );
    let mut map = MapBuilder::new(None, StringBuilder::new(), Int32Builder::new());
    for (k, v) in [("b", 1), ("a", 2), ("b", 3)] {
        map.keys().append_value(k);
        map.values().append_value(v);
    }
    map.append(true)?;
    assert_eq!(
        one(Arc::new(map.finish()))?.1,
        vec![json!(r#"{"b":1,"a":2,"b":3}"#)]
    );
    Ok(())
}

#[test]
fn a_huge_void_batch_converts_only_the_rows_asked_for() -> Result<(), Box<dyn std::error::Error>> {
    // A few hundred bytes of IPC for 10^12 rows: reading it builds no row, and a row far in is one row.
    let rows = 1_000_000_000_000_usize;
    let b = decode(&ipc(vec![(
        "v",
        Arc::new(arrow_array::NullArray::new(rows)) as ArrayRef,
    )])?)?;
    assert_eq!(b.len(), rows);
    assert_eq!(b.row(rows - 1), Some(Ok((vec![Value::Null], 6))));
    assert_eq!(b.row(rows), None);
    Ok(())
}

#[test]
fn a_time_in_seconds_past_the_i32_millis_range_is_shown() -> Result<(), Box<dyn std::error::Error>>
{
    let late: ArrayRef = Arc::new(arrow_array::Time32SecondArray::from(vec![86_399]));
    assert_eq!(one(late)?.1, vec![json!("23:59:59")]);
    let over: ArrayRef = Arc::new(arrow_array::Time32SecondArray::from(vec![i32::MAX]));
    assert!(
        top(over.as_ref(), &Shown::Arrow)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
            .contains("one day")
    );
    Ok(())
}

/// The texts of Spark 4.2.0's `CAST(c AS STRING)`, executed (`spark-shell`, `local[1]`).
#[test]
fn intervals_are_shown_as_spark_casts_them() {
    use super::{calendar_text, day_time_text, year_month_text};
    let ym = [
        (12, (0, 0), "INTERVAL '1' YEAR"),
        (14, (0, 1), "INTERVAL '1-2' YEAR TO MONTH"),
        (-3, (1, 1), "INTERVAL '-3' MONTH"),
        (-23, (0, 1), "INTERVAL '-1-11' YEAR TO MONTH"),
        (i32::MIN, (0, 1), "INTERVAL '-178956970-8' YEAR TO MONTH"),
    ];
    for (months, fields, text) in ym {
        assert_eq!(year_month_text(months, fields), text);
    }
    let s = 1_000_000_i64;
    let dt = [
        (
            ((24 + 2) * 3600 + 3 * 60 + 4) * s + 500_000,
            (0, 3),
            "INTERVAL '1 02:03:04.5' DAY TO SECOND",
        ),
        (3 * 86_400 * s, (0, 0), "INTERVAL '3' DAY"),
        (
            -(2 * 3600 + 30 * 60) * s,
            (1, 2),
            "INTERVAL '-02:30' HOUR TO MINUTE",
        ),
        (5 * s + 1, (3, 3), "INTERVAL '05.000001' SECOND"),
        (-123_000, (0, 3), "INTERVAL '-0 00:00:00.123' DAY TO SECOND"),
        (
            ((2536 * 24 + 2) * 3600 + 53 * 60 + 52) * s + 851_746,
            (0, 3),
            "INTERVAL '2536 02:53:52.851746' DAY TO SECOND",
        ),
        (0, (0, 3), "INTERVAL '0 00:00:00' DAY TO SECOND"),
        (12 * s, (2, 3), "INTERVAL '00:12' MINUTE TO SECOND"),
        // Spark's own text for `Long.MinValue` (`IntervalUtils`' special case).
        (
            i64::MIN,
            (0, 3),
            "INTERVAL '-106751991 04:00:54.775808' DAY TO SECOND",
        ),
        (i64::MIN, (1, 1), "INTERVAL '-2562047788' HOUR"),
        (
            i64::MIN,
            (2, 3),
            "INTERVAL '-153722867280:54.775808' MINUTE TO SECOND",
        ),
        (i64::MIN, (3, 3), "INTERVAL '-9223372036854.775808' SECOND"),
    ];
    for (micros, fields, text) in dt {
        assert_eq!(day_time_text(micros, fields), text);
    }
    let ns = 1_000_i64;
    let cal = [
        (
            IntervalMonthDayNano::new(14, 3, ((4 * 3600 + 5 * 60 + 6) * s + 500_000) * ns),
            "1 years 2 months 3 days 4 hours 5 minutes 6.5 seconds",
        ),
        (IntervalMonthDayNano::new(0, 0, 0), "0 seconds"),
        (IntervalMonthDayNano::new(0, 0, 999), "0 seconds"),
        (
            IntervalMonthDayNano::new(-12, -2, -250_000 * ns),
            "-1 years -2 days -0.25 seconds",
        ),
        (IntervalMonthDayNano::new(1, 0, 0), "1 months"),
    ];
    for (v, text) in cal {
        assert_eq!(calendar_text(v), text);
    }
}

#[test]
fn intervals_without_the_schema_read_as_sparks_arrow_types()
-> Result<(), Box<dyn std::error::Error>> {
    let ym: ArrayRef = Arc::new(arrow_array::IntervalYearMonthArray::from(vec![14]));
    assert_eq!(
        one(ym)?,
        (
            "interval year to month".to_owned(),
            vec![json!("INTERVAL '1-2' YEAR TO MONTH")]
        )
    );
    let dt: ArrayRef = Arc::new(arrow_array::DurationMicrosecondArray::from(vec![-123_000]));
    assert_eq!(
        one(dt)?,
        (
            "interval day to second".to_owned(),
            vec![json!("INTERVAL '-0 00:00:00.123' DAY TO SECOND")]
        )
    );
    let cal: ArrayRef = Arc::new(arrow_array::IntervalMonthDayNanoArray::from(vec![
        IntervalMonthDayNano::new(0, 3, 0),
    ]));
    assert_eq!(one(cal)?, ("interval".to_owned(), vec![json!("3 days")]));
    let seconds: ArrayRef = Arc::new(arrow_array::DurationSecondArray::from(vec![1]));
    assert!(matches!(
        decode(&ipc(vec![("d", seconds)])?).err(),
        Some(RowError::NotShown(_))
    ));
    Ok(())
}

fn proto_type(f: impl FnOnce(&mut proto::DataType)) -> proto::DataType {
    let mut t = proto::DataType::default();
    f(&mut t);
    t
}

fn proto_interval(start: i32, end: i32) -> Option<proto::IntervalType> {
    Some(proto::IntervalType {
        start_field: Some(start),
        end_field: Some(end),
    })
}

fn schema(fields: Vec<proto::DataType>) -> proto::DataType {
    proto_type(|t| {
        t.r#struct = Some(proto::StructType {
            fields: fields
                .into_iter()
                .map(|f| proto::StructField {
                    name: "c".to_owned(),
                    data_type: Some(Box::new(f)),
                })
                .collect(),
        });
    })
}

#[test]
fn the_schema_names_interval_fields_time_precision_and_collation_nested_too()
-> Result<(), Box<dyn std::error::Error>> {
    use arrow_array::builder::PrimitiveBuilder;
    use arrow_array::types::{IntervalMonthDayNanoType, IntervalYearMonthType};
    let year = proto_type(|t| t.year_month_interval = proto_interval(0, 0));
    let month = proto_type(|t| t.year_month_interval = proto_interval(1, 1));
    let hour_minute = proto_type(|t| t.day_time_interval = proto_interval(1, 2));
    let day = proto_type(|t| t.day_time_interval = proto_interval(0, 0));
    let time = |p: Option<i32>| proto_type(|t| t.time = Some(proto::TimeType { precision: p }));
    let lcase = proto_type(|t| {
        t.string = Some(proto::StringType {
            collation: "UTF8_LCASE".to_owned(),
        });
    });
    let array = proto_type(|t| {
        t.array = Some(proto::ArrayType {
            element_type: Some(Box::new(month.clone())),
            contains_null: true,
        });
    });
    let st = proto_type(|t| {
        t.r#struct = Some(proto::StructType {
            fields: vec![
                proto::StructField {
                    name: "t".to_owned(),
                    data_type: Some(Box::new(time(None))),
                },
                proto::StructField {
                    name: "i".to_owned(),
                    data_type: Some(Box::new(day.clone())),
                },
            ],
        });
    });
    let map = proto_type(|t| {
        t.map = Some(proto::MapType {
            key_type: Some(Box::new(proto::DataType::default())),
            value_type: Some(Box::new(proto::DataType::default())),
        });
    });
    let types = ResultTypes::of(&schema(vec![
        year,
        hour_minute,
        time(Some(3)),
        lcase,
        array,
        st,
        map,
    ]));

    let list: ArrayRef = Arc::new(
        ListArray::from_iter_primitive::<IntervalYearMonthType, _, _>(vec![Some(vec![Some(-3)])]),
    );
    let structs: ArrayRef = Arc::new(StructArray::from(vec![
        (
            Arc::new(Field::new(
                "t",
                DataType::Time64(arrow_schema::TimeUnit::Nanosecond),
                true,
            )),
            Arc::new(arrow_array::Time64NanosecondArray::from(vec![
                45_296_000_000_000,
            ])) as ArrayRef,
        ),
        (
            Arc::new(Field::new(
                "i",
                DataType::Duration(arrow_schema::TimeUnit::Microsecond),
                true,
            )),
            Arc::new(arrow_array::DurationMicrosecondArray::from(vec![
                86_400_000_000,
            ])) as ArrayRef,
        ),
    ]));
    let mut maps = MapBuilder::new(
        None,
        StringBuilder::new(),
        PrimitiveBuilder::<IntervalMonthDayNanoType>::new(),
    );
    maps.keys().append_value("k");
    maps.values()
        .append_value(IntervalMonthDayNano::new(0, 1, 0));
    maps.append(true)?;
    let columns: Vec<(&str, ArrayRef)> = vec![
        (
            "y",
            Arc::new(arrow_array::IntervalYearMonthArray::from(vec![14])),
        ),
        (
            "hm",
            Arc::new(arrow_array::DurationMicrosecondArray::from(vec![
                -(2 * 3600 + 30 * 60) * 1_000_000,
            ])),
        ),
        (
            "t",
            Arc::new(arrow_array::Time64NanosecondArray::from(vec![
                45_296_500_000_000,
            ])),
        ),
        ("s", Arc::new(StringArray::from(vec!["a"]))),
        ("a", list),
        ("st", structs),
        ("m", Arc::new(maps.finish())),
    ];
    let ipc = ipc(columns)?;
    let b = super::decode(&ipc, Some(&types))?;
    let names: Vec<_> = b.columns.iter().map(|c| c.type_name.as_str()).collect();
    assert_eq!(
        names,
        [
            "interval year",
            "interval hour to minute",
            "time(3)",
            "string collate UTF8_LCASE",
            "array<interval month>",
            "struct<t:time(6),i:interval day>",
            "map<string,interval>",
        ]
    );
    let row = b.row(0).ok_or("row")??.0;
    assert_eq!(
        row,
        vec![
            json!("INTERVAL '1' YEAR"),
            json!("INTERVAL '-02:30' HOUR TO MINUTE"),
            json!("12:34:56.5"),
            json!("a"),
            json!(r#"["INTERVAL '-3' MONTH"]"#),
            json!(r#"{"t":"12:34:56","i":"INTERVAL '1' DAY"}"#),
            json!(r#"{"k":"1 days"}"#),
        ]
    );

    // Types that are not the stream's (another column count) are not used: the Arrow types speak.
    let one_type = ResultTypes::of(&schema(vec![proto_type(|t| {
        t.year_month_interval = proto_interval(0, 0);
    })]));
    let b = super::decode(&ipc, Some(&one_type))?;
    assert_eq!(
        b.columns.first().map(|c| c.type_name.as_str()),
        Some("interval year to month")
    );
    Ok(())
}

#[test]
fn result_types_keep_only_what_arrow_does_not_say_and_read_back()
-> Result<(), Box<dyn std::error::Error>> {
    let plain = proto::DataType::default();
    let binary = proto_type(|t| {
        t.string = Some(proto::StringType {
            collation: "UTF8_BINARY".to_owned(),
        });
    });
    let odd = proto_type(|t| {
        t.string = Some(proto::StringType {
            collation: "a b".to_owned(),
        });
    });
    let backwards = proto_type(|t| t.day_time_interval = proto_interval(3, 0));
    let past = proto_type(|t| t.year_month_interval = proto_interval(0, 2));
    let negative = proto_type(|t| {
        t.time = Some(proto::TimeType {
            precision: Some(-1),
        })
    });
    let defaults = proto_type(|t| {
        t.day_time_interval = Some(proto::IntervalType::default());
    });
    let default_months = proto_type(|t| t.year_month_interval = proto_interval(0, 1));
    let time = |p| proto_type(|t| t.time = Some(proto::TimeType { precision: Some(p) }));
    let (default_time, millis) = (time(6), time(3));
    let array_of = |element: proto::DataType| {
        proto_type(|t| {
            t.array = Some(proto::ArrayType {
                element_type: Some(Box::new(element)),
                contains_null: true,
            });
        })
    };
    let types = ResultTypes::of(&schema(vec![
        plain,
        binary,
        odd,
        backwards,
        past,
        negative,
        defaults,
        default_months,
        default_time.clone(),
        array_of(default_time),
        array_of(millis),
    ]));
    let stored = types.to_value().ok_or("kept")?;
    assert_eq!(
        stored,
        json!([
            {"t": "arrow"}, {"t": "arrow"}, {"t": "arrow"}, {"t": "arrow"}, {"t": "arrow"},
            {"t": "arrow"}, {"t": "arrow"}, {"t": "arrow"}, {"t": "arrow"}, {"t": "arrow"},
            {"t": "array", "element": {"t": "time", "precision": 3}}
        ])
    );
    assert_eq!(ResultTypes::from_value(&stored), Some(types));

    // Types that say nothing more than Arrow are not kept at all.
    let all_plain = ResultTypes::of(&schema(vec![proto::DataType::default(); 3]));
    assert_eq!(
        (all_plain.to_value(), all_plain),
        (None, ResultTypes::default())
    );
    assert_eq!(ResultTypes::from_value(&json!({"no": 1})), None);
    assert_eq!(
        ResultTypes::of(&proto::DataType::default()),
        ResultTypes::default()
    );
    // A stored pair that does not read falls back to the Arrow type's default fields.
    let stored = ResultTypes::from_value(&json!([{"t": "year_month", "start": 1, "end": 0}]));
    let shown = stored.as_ref().and_then(|t| t.0.first());
    assert_eq!(shown.map(Shown::year_month), Some((0, 1)));
    assert_eq!(Shown::DayTime { start: 2, end: 9 }.day_time(), (0, 3));
    Ok(())
}

/// Types past the stored bound are not kept, never refused by the column: every page then reads the Arrow types.
#[test]
fn result_types_past_the_bound_are_not_kept() -> Result<(), Box<dyn std::error::Error>> {
    let lcase = proto_type(|t| {
        t.string = Some(proto::StringType {
            collation: "UTF8_LCASE".to_owned(),
        });
    });
    // One collated column is 43 bytes of compact JSON and a comma.
    let per_column =
        serde_json::to_vec(&ResultTypes::of(&schema(vec![lcase.clone()])).0)?.len() - 1;
    let fits = (super::STORED_TYPES_MAX - 1) / per_column;
    let kept = ResultTypes::of(&schema(vec![lcase.clone(); fits]));
    let stored = kept.to_value().ok_or("kept")?;
    assert!(serde_json::to_vec(&stored)?.len() <= super::STORED_TYPES_MAX);
    // The column's own bound holds as `jsonb` prints it: a space after each `:` and `,`.
    let printed = serde_json::to_string(&stored)?
        .replace(':', ": ")
        .replace(',', ", ");
    assert!(printed.len() <= 262_144, "{}", printed.len());
    let over = ResultTypes::of(&schema(vec![lcase; fits + 2]));
    assert_eq!((over.to_value(), over), (None, ResultTypes::default()));
    Ok(())
}
