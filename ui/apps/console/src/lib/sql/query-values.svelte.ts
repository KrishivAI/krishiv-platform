// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The values of the parameters (`:name`) a saved query declares: what the person typed, or the default. A run binds
// them with their types. Loaded with the first query that declares one.
import type { QueryParameter } from "#lib/alerts/query.ts";
import * as m from "#lib/i18n/gen/query_values.ts";
import { codeOf } from "./schedule-rows.ts";

/** A whole number that a BIGINT holds. */
const isLong = (text: string): boolean => {
  if (!/^[+-]?\d+$/.test(text)) return false;
  const n = BigInt(text.replace("+", ""));
  return BigInt.asIntN(64, n) === n;
};

/** For each type a saved query may declare: the SQL type, whether a text is one, and what is asked for when it is not. */
const TYPES: Record<string, { sql: string; is: (text: string) => boolean; ask: () => string }> = {
  string: { sql: "STRING", is: () => true, ask: m.needed },
  long: { sql: "BIGINT", is: isLong, ask: m.neededWhole },
  double: { sql: "DOUBLE", is: (t) => t !== "" && Number.isFinite(Number(t)), ask: m.neededNumber },
  boolean: { sql: "BOOLEAN", is: (t) => t === "true" || t === "false", ask: m.needed },
  date: { sql: "DATE", is: (t) => /^\d{4}-\d\d-\d\d$/.test(t), ask: m.neededDate },
  timestamp: {
    sql: "TIMESTAMP",
    // What the server takes as a saved default: a space for the `T`, and no seconds, too.
    is: (t) => /^\d{4}-\d\d-\d\d[Tt ]\d\d:\d\d(:\d\d(\.\d{1,9})?)?([Zz]|[+-]\d\d:\d\d)$/.test(t),
    ask: m.neededTime,
  },
};
/** A type of a later server binds as text. */
const typeOf = (p: QueryParameter) => TYPES[p.type] ?? TYPES.string!;

/** The words a value may follow, as the engine has them (`parameter_markers` of its parser): its reserved words, those
 * that start a clause and its operators. After any other word, and after `END`, `:name` is a field. */
const BEFORE_VALUE = new Set(
  (
    "all and anti any as authorization between both by call case cast check cluster collate collation collations " +
    "column constraint create cross current_date current_path current_schema current_time current_timestamp " +
    "current_user default distinct distribute div else escape except execute false fetch filter for foreign from " +
    "full grant group having ilike in inner intersect interval into is join lateral leading left like limit minus " +
    "natural not null offset on only or order outer overlaps pivot primary qualify recursive references regexp " +
    "right rlike select semi session_user set some sort sql table tablesample then time to trailing union unique " +
    "unknown unpivot user using values watermark when where window with within"
  ).split(" "),
);

/** Where `sql` reads `:name`: not in `::name`, nor in the field of a variant (`v:name`, `v :name`, `` `v`:name ``,
 * `f(v) :name`). */
function reads(sql: string, name: string): number[] {
  // What a hint ends with is not a value: `/*+ BROADCAST(t) */ :name`.
  const code = codeOf(sql, ";");
  return [...code.matchAll(new RegExp(`(?<![\\w:]):${name}\\b`, "g"))]
    .map((found) => found.index)
    .filter((at) => {
      // A value has ended before a field.
      const before = code.slice(0, at).trimEnd();
      const last = before.length - 1;
      // Quoted text is blanked in `code` but for its first place. A name has fields; a text goes on with a value.
      if (code[last] !== sql[last]) return !/[`"]/.test(sql[last] ?? "");
      if (/[)\]]$/.test(before)) return false;
      const word = /[\p{L}\p{N}_]+$/u.exec(before)?.[0];
      return word === undefined || BEFORE_VALUE.has(word.toLowerCase());
    });
}

export type Bound = Record<string, { value: string | number | boolean | null; type: string }>;

export class QueryValues {
  readonly parameters: readonly QueryParameter[];
  /** By `:name`: `constructor` is a name too, and every object has one. */
  typed = $state<Record<`:${string}`, string>>({});
  /** A run was asked for while a value was missing: the fields say which. */
  asked = $state(false);

  constructor(parameters: readonly QueryParameter[], typed: QueryValues["typed"] = {}) {
    this.parameters = parameters;
    this.typed = { ...typed };
  }

  /** The value as text; undefined when there is none. */
  text(p: QueryParameter): string | undefined {
    const t = this.typed[`:${p.name}`] ?? p.default ?? undefined;
    return t !== undefined && p.type !== "string" ? t.trim() : t;
  }

  /** The value as it is sent: a time to the microsecond, all that a statement takes, with the letters a cast reads. */
  #sent(p: QueryParameter): string {
    const t = this.text(p) ?? "";
    return p.type === "timestamp" ? t.toUpperCase().replace(/(\.\d{6})\d+/, "$1") : t;
  }

  /** What is wrong with a value, or undefined. */
  problem(p: QueryParameter): string | undefined {
    const t = this.text(p);
    return t !== undefined && typeOf(p).is(t) ? undefined : typeOf(p).ask();
  }

  /** The declared parameters that `sql` reads. */
  used(sql: string): QueryParameter[] {
    return this.parameters.filter((p) => reads(sql, p.name).length > 0);
  }

  /** The first parameter of `sql` without a value; from now on the fields say so. */
  missing(sql: string): string | undefined {
    const first = this.used(sql).find((p) => this.problem(p) !== undefined);
    this.asked = first !== undefined;
    return first?.name;
  }

  /** The values `sql` reads, as a statement binds them. */
  bound(sql: string): Bound {
    return Object.fromEntries(
      this.used(sql).map((p) => {
        const t = this.#sent(p);
        const value = p.type === "boolean" ? t === "true" : p.type === "double" ? Number(t) : t;
        return [p.name, { value, type: typeOf(p).sql }];
      }),
    );
  }

  /** `sql` for a job with its values. A job binds text only, so each other type is made in the text. */
  forJob(sql: string): { sql: string; parameters: { name: string; value: string }[] } {
    const used = this.used(sql);
    const casts = used
      .filter((p) => typeOf(p).sql !== "STRING")
      .flatMap((p) => reads(sql, p.name).map((at) => ({ at, p })))
      .sort((a, b) => b.at - a.at);
    let text = sql;
    for (const { at, p } of casts) {
      const end = at + p.name.length + 1;
      text = `${text.slice(0, at)}CAST(:${p.name} AS ${typeOf(p).sql})${text.slice(end)}`;
    }
    return { sql: text, parameters: used.map((p) => ({ name: p.name, value: this.#sent(p) })) };
  }

  /** The parameters `sql` reads, as a saved query's document declares them. */
  declared(sql: string): { name: string; type: string; default?: string }[] {
    return this.used(sql).map(({ name, type, default: d }) => ({ name, type, ...(d === null ? {} : { default: d }) }));
  }

  /** These with their values, and those of `others` for a text that goes under another one. Of two with one name this
   * one's value counts, its default included; without one, the other's. */
  with(others?: QueryValues): QueryValues {
    const rest = others?.parameters.filter((p) => !this.parameters.some((own) => own.name === p.name)) ?? [];
    const typed = { ...others?.typed };
    for (const own of this.parameters) if (this.text(own) !== undefined) delete typed[`:${own.name}`];
    return new QueryValues([...rest, ...this.parameters], { ...typed, ...this.typed });
  }
}
