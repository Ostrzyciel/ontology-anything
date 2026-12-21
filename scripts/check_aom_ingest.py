"""Verify public CLI output through an in-process FastMCP client."""
import asyncio
from collections import Counter
import json
import os
import sqlite3
import subprocess
import sys
from dataclasses import replace
from pathlib import Path

from fastmcp import Client
from fastmcp.exceptions import ToolError
from auto_ontology_mcp.config import Settings
from auto_ontology_mcp.server import build_server


async def check(scratch):
    home = scratch / "store"
    settings = replace(Settings.from_env(), home=home, store_path=home / "ontology.db",
                       vault=None, token=None, semantic_search=False)
    async with Client(build_server(settings)) as client:
        async def call(tool, **args):
            response = await client.call_tool(tool, args)
            return json.loads(response.content[0].text)

        await call("ingest_ontology_anything", payload=(scratch / "repairs.json").read_text())
        query = "SELECT name, approved FROM repairs"
        for clause, expect_warning in [("", True), (" WHERE approved = TRUE", True),
                                       (" WHERE approved = FALSE", False)]:
            for tool in ("validate_sql", "run_sql"):
                result = await call(tool, datasource="knowledge", sql=query + clause + " ORDER BY name",
                                    question="미승인 수리")
                warned = any("repairs.approved = 0" in w for w in result["warnings"])
                assert warned == expect_warning, (tool, clause, result)
                if tool == "run_sql" and not clause:
                    assert result["rows"] == [["brake", 0], ["pump", 1], ["valve", None]], result
                if tool == "run_sql" and not expect_warning:
                    assert result["rows"] == [["brake", 0]], result

        payload = (scratch / "contracts.json").read_text()
        for _ in range(2):
            await call("ingest_ontology_anything", payload=payload)
        for stamp, value, locator, evidence in [
            ("2026-01-31T00:00:00Z", 100, "chars 49-108",
             "C7,100,2026-01-01,2026-01-05T00:00:00Z,2026-02-10T00:00:00Z"),
            ("2026-02-10T00:00:00Z", 120, "chars 109-147",
             "C7,120,2026-01-01,2026-02-10T00:00:00Z"),
        ]:
            result = await call("read_fact", entity="Contract", keys={"name": "C7"},
                                field="amount", valid_at="2026-01-15", known_at=stamp)
            assert result["status"] == "confirmed", result
            assert [(f["value"], f["source"], f["locator"], f["evidence"])
                    for f in result["facts"]] == [(value, "contracts.csv", locator, evidence)], result

        async def stored_source(payload):
            imported = await call("ingest_ontology_anything", payload=payload)
            result = await call("get_source", source=str(imported["source_id"]))
            return result["source"]

        uri = "https://wiki.example.com/team"
        files = {}
        ids = set()
        for line in (scratch / "files.jsonl").read_text().splitlines():
            row = json.loads(line)
            source = await stored_source(json.dumps(row["ontology"]))
            files[row["file"]] = (source["title"], source["uri"])
            ids.add(source["id"])
        assert files == {"Meeting.md": ("Meeting", uri + "/Meeting.md"),
                         "Archive/Meeting.md": ("Archive/Meeting.md", uri + "/Archive/Meeting.md")}, files
        assert len(ids) == 2, ids
        source = await stored_source((scratch / "merged.json").read_text())
        assert (source["title"], source["uri"]) == ("Reports", uri), source
        assert source["id"] not in ids, source

        v1_raw = (scratch / "manual_v1.json").read_text()
        v2_raw = (scratch / "manual_v2.json").read_text()
        v1_doc = json.loads(v1_raw)
        v2_doc = json.loads(v2_raw)
        v1_by_heading = {p["heading"]: p for p in v1_doc["passages"]}
        v2_by_heading = {p["heading"]: p for p in v2_doc["passages"]}
        v1_short = v1_by_heading["Overview"]
        v1_long = v1_by_heading["Escalation Procedure"]
        v2_long = v2_by_heading["Escalation Procedure"]
        assert len(v1_short["text"]) <= 600, v1_short
        assert len(v1_long["text"]) > 600 and "tailmarkerv1" in v1_long["text"][600:], v1_long
        assert len(v2_long["text"]) > 600 and "tailmarkerv2" in v2_long["text"][600:], v2_long

        imported_v1 = await call("ingest_ontology_anything", payload=v1_raw)
        manual_id = imported_v1["source_id"]

        short_search = await call("search_text", query="briefmarker", kinds=["passage"])
        short_hit, = short_search["hits"]
        assert short_hit["truncated"] is False, short_hit
        assert short_hit["text"] == v1_short["text"], short_hit
        assert short_hit["passage_ref"], short_hit

        long_search = await call("search_text", query="escalationbeacon", kinds=["passage"])
        long_hit, = long_search["hits"]
        assert long_hit["truncated"] is True, long_hit
        assert long_hit["text"] == v1_long["text"][:600] + "…", long_hit
        assert "tailmarkerv1" not in long_hit["text"], long_hit
        v1_ref = long_hit["passage_ref"]
        assert v1_ref, long_hit

        opened = await call("get_source", source=f"source:{manual_id}", passage_ref=v1_ref)
        passage = opened["passage"]
        assert passage["text"] == v1_long["text"] and "tailmarkerv1" in passage["text"], opened
        assert passage["heading"] == "Escalation Procedure", opened
        assert passage["locator"] == v1_long["locator"] and passage["locator"].startswith("lines "), opened
        assert passage["passage_kind"] == "quote", opened
        assert passage["passage_ref"] == v1_ref, opened
        assert passage["fact_status"] == "unverified", opened
        assert opened["warnings"] == [], opened

        async def expect_reopen_error(**args):
            try:
                await client.call_tool("get_source", args)
            except ToolError as exc:
                msg = str(exc)
                assert "search_text" in msg, msg
                for fragment in ("escalationbeacon", "tailmarkerv1", "tailmarkerv2"):
                    assert fragment not in msg, msg
                return
            raise AssertionError(f"expected ToolError for {args}")

        await expect_reopen_error(source="Operations Manual", passage_ref=v1_ref)

        imported_v2 = await call("ingest_ontology_anything", payload=v2_raw)
        assert imported_v2["source_id"] == manual_id, (imported_v2, manual_id)
        await expect_reopen_error(source=f"source:{manual_id}", passage_ref=v1_ref)

        long_search_v2 = await call("search_text", query="escalationbeacon", kinds=["passage"])
        long_hit_v2, = long_search_v2["hits"]
        assert long_hit_v2["truncated"] is True, long_hit_v2
        assert long_hit_v2["text"] == v2_long["text"][:600] + "…", long_hit_v2
        assert "tailmarkerv2" not in long_hit_v2["text"], long_hit_v2
        v2_ref = long_hit_v2["passage_ref"]
        assert v2_ref and v2_ref != v1_ref, (v2_ref, v1_ref)

        opened_v2 = await call("get_source", source=f"source:{manual_id}", passage_ref=v2_ref)
        passage_v2 = opened_v2["passage"]
        assert passage_v2["text"] == v2_long["text"] and "tailmarkerv2" in passage_v2["text"], opened_v2
        assert passage_v2["heading"] == "Escalation Procedure", opened_v2
        assert passage_v2["locator"] == v2_long["locator"] and passage_v2["locator"].startswith("lines "), opened_v2
        assert passage_v2["passage_kind"] == "quote", opened_v2
        assert passage_v2["passage_ref"] == v2_ref, opened_v2
        assert passage_v2["fact_status"] == "unverified", opened_v2
        assert opened_v2["warnings"] == [], opened_v2

        # AOM-281 multi-source discovery and cross-source SQL validation/execution parity.
    xs_home = scratch / "store_xs"
    xs_settings = replace(
        Settings.from_env(),
        home=xs_home,
        store_path=xs_home / "ontology.db",
        vault=None,
        token=None,
        semantic_search=False,
    )
    async with Client(build_server(xs_settings)) as xs_client:
        async def call(tool, **args):
            response = await xs_client.call_tool(tool, args)
            return json.loads(response.content[0].text)

        await call("ingest_ontology_anything", payload=(scratch / "xs_contracts.json").read_text())
        billing_db = scratch / "billing.sqlite"
        with sqlite3.connect(billing_db) as con:
            con.executescript(
                """
                CREATE TABLE invoices (
                    invoice_id INTEGER PRIMARY KEY,
                    name TEXT NOT NULL UNIQUE,
                    billed_amount INTEGER NOT NULL
                );
                INSERT INTO invoices (invoice_id, name, billed_amount)
                VALUES (1, 'C7', 120), (2, 'C8', 80);
                """
            )
        await call("add_datasource", name="billing", url=f"sqlite:///{billing_db}")
        await call(
            "save_table_terms",
            table="invoices",
            terms=[
                {
                    "name": "Invoice",
                    "description": "Billing invoice linked to a contract by name.",
                    "columns": [
                        {"column": "invoice_id", "display_name": "Invoice ID"},
                        {"column": "name", "display_name": "Contract Name"},
                        {"column": "billed_amount", "display_name": "Billed Amount"},
                    ],
                }
            ],
            datasource="billing",
        )

        search_all = await call("search_ontology", query="contract", datasource="*")
        assert {"billing", "knowledge"} <= set(search_all["datasources"]), search_all
        assert search_all["hits"], search_all
        assert all(h.get("datasource") in search_all["datasources"] for h in search_all["hits"]), search_all
        assert {"billing", "knowledge"} <= {h["datasource"] for h in search_all["hits"]}, search_all
        if search_all.get("text_hits"):
            assert all(th.get("datasource") in search_all["datasources"] for th in search_all["text_hits"]), search_all

        ans = await call(
            "check_answerable",
            question="Compare invoice billed amount with contract amount",
            entities=["Invoice", "Contract"],
            datasource="*",
        )
        assert ans["verdict"] == "answerable", ans
        by_entity = {e["entity"]: e for e in ans["entities"]}
        assert by_entity["Invoice"]["datasource"] == "billing", ans
        assert by_entity["Contract"]["datasource"] == "knowledge", ans
        cross_links = [lnk for lnk in ans["links"] if lnk["state"] == "cross_source"]
        assert cross_links, ans
        assert any(
            "billing.invoices.name" in c["on"] and "knowledge.contracts.name" in c["on"]
            for lnk in cross_links
            for c in lnk["candidates"]
        ), ans

        ctx = await call(
            "get_query_context",
            terms=["billing.Invoice", "knowledge.Contract"],
            datasource="billing,knowledge",
        )
        assert ctx["dialect"] == "sqlite", ctx
        assert ctx["datasources"] == ["billing", "knowledge"], ctx
        qualified = {t["name"]: t["qualified_table"] for t in ctx["terms"]}
        assert qualified == {
            "Invoice": "billing.invoices",
            "Contract": "knowledge.contracts",
        }, ctx
        name_join = next(
            (
                j
                for j in ctx["cross_source_joins"]
                if "billing.invoices.name" in j["on"] and "knowledge.contracts.name" in j["on"]
            ),
            None,
        )
        assert name_join is not None, ctx
        assert any("fan-out" in c.lower() for c in name_join["cautions"]), name_join
        assert any(
            "knowledge.contracts" in w and "superseded" in w for w in ctx.get("warnings", [])
        ), ctx

        cross_sql = (
            "SELECT i.name, SUM(c.amount) AS contract_total "
            "FROM billing.invoices i "
            "JOIN knowledge.contracts c ON c.name = i.name "
            "GROUP BY i.name"
        )
        val = await call(
            "validate_sql",
            datasource="billing",
            sql=cross_sql,
            question="Compare invoice billed amount with contract amount",
        )
        assert val["valid"] is True, val
        assert {"Invoice", "Contract"} <= {t["term"] for t in val["grounding"]["terms"]}, val
        assert val["applied_joins"], val
        assert val["term_review_status"], val
        assert val["verification_questions"], val
        assert any("contracts" in w and "superseded" in w for w in val["warnings"]), val

        ran_all = await call("run_sql", datasource="billing", sql=cross_sql, current=False)
        assert ran_all["rows"] == [["C7", 220]], ran_all
        assert {"Invoice", "Contract"} <= {t["term"] for t in ran_all["grounding"]["terms"]}, ran_all
        assert ran_all["applied_joins"], ran_all
        assert any("contracts" in w and "superseded" in w for w in ran_all["warnings"]), ran_all

        ran_curr = await call("run_sql", datasource="billing", sql=cross_sql, current=True)
        assert ran_curr["rows"] == [["C7", 120]], ran_curr
        assert not any("superseded" in w for w in ran_curr["warnings"]), ran_curr

        ran_report = await call("run_sql", datasource="billing", sql=cross_sql, policy="report")
        assert ran_report.get("authorized_only") is True, ran_report
        assert ran_report["rows"] == [], ran_report

        ran_empty = await call(
            "run_sql",
            datasource="billing",
            sql=(
                "SELECT i.name, c.amount "
                "FROM billing.invoices i "
                "JOIN knowledge.contracts c ON c.name = i.name "
                "WHERE c.amount > 999999"
            ),
        )
        assert ran_empty["rows"] == [], ran_empty
        assert any(
            "999999" in w and ("range" in w.lower() or "matches no row" in w.lower())
            for w in ran_empty["warnings"]
        ), ran_empty

    # AOM-290 five question-guided SQL checks (English and Korean) on an OA-extracted library payload.
    library_raw = (scratch / "library.json").read_text()
    library_doc = json.loads(library_raw)
    tables_by_entity = {e["name"]: e["table"] for e in library_doc["entities"]}
    assert tables_by_entity == {
        "Branch": "branches",
        "Member": "members",
        "Copy": "copies",
        "Hold": "holds",
        "Loan": "loans",
    }, tables_by_entity

    lib_home = scratch / "store_library"
    lib_settings = replace(
        Settings.from_env(),
        home=lib_home,
        store_path=lib_home / "ontology.db",
        vault=None,
        token=None,
        semantic_search=False,
    )
    async with Client(build_server(lib_settings)) as lib_client:
        async def call(tool, **args):
            response = await lib_client.call_tool(tool, args)
            return json.loads(response.content[0].text)

        ingested = await call("ingest_ontology_anything", payload=library_raw)
        assert set(ingested["entities_defined"]) == {"Branch", "Member", "Copy", "Hold", "Loan"}, ingested

        pitfall_cases = [
            # 1. boundary_operator (EN + KO)
            (
                "boundary_operator_en",
                "How many loans have a fine amount of more than 50?",
                "SELECT COUNT(*) FROM loans WHERE fine_amount >= 50",
                "SELECT COUNT(*) FROM loans WHERE fine_amount > 50",
                ("operator", "fine_amount > 50"),
                [[2]],
                [[1]],
            ),
            (
                "boundary_operator_ko",
                "벌금이 50 이상인 대출은 몇 건인가?",
                "SELECT COUNT(*) FROM loans WHERE fine_amount > 50",
                "SELECT COUNT(*) FROM loans WHERE fine_amount >= 50",
                ("operator", "fine_amount >= 50"),
                [[1]],
                [[2]],
            ),
            # 2. date_column_choice (EN + KO)
            (
                "date_column_choice_en",
                "How many loans have a ready date in May 2026?",
                "SELECT COUNT(*) FROM loans WHERE loan_date >= '2026-05-01' AND loan_date < '2026-06-01'",
                "SELECT COUNT(*) FROM loans WHERE ready_date >= '2026-05-01' AND ready_date < '2026-06-01'",
                ("ready_date", "loans.loan_date"),
                [[3]],
                [[2]],
            ),
            (
                "date_column_choice_ko",
                "준비일이 2026년 5월인 대출은 몇 건인가?",
                "SELECT COUNT(*) FROM loans WHERE loan_date >= '2026-05-01' AND loan_date < '2026-06-01'",
                "SELECT COUNT(*) FROM loans WHERE ready_date >= '2026-05-01' AND ready_date < '2026-06-01'",
                ("ready_date", "loans.loan_date"),
                [[3]],
                [[2]],
            ),
            # 3a. target_table count aggregation (EN + KO)
            (
                "target_table_count_en",
                "How many copies are at branches in Seoul?",
                "SELECT COUNT(*) FROM branches WHERE city = 'Seoul'",
                "SELECT COUNT(*) FROM copies c JOIN branches b ON b.id = c.branch_id WHERE b.city = 'Seoul'",
                ("table", "copies"),
                [[1]],
                [[2]],
            ),
            (
                "target_table_count_ko",
                "Seoul 지점의 사본은 몇 권인가?",
                "SELECT COUNT(*) FROM branches WHERE city = 'Seoul'",
                "SELECT COUNT(*) FROM copies c JOIN branches b ON b.id = c.branch_id WHERE b.city = 'Seoul'",
                ("table", "copies"),
                [[1]],
                [[2]],
            ),
            # 3b. target_table NOT EXISTS anti-join (EN + KO)
            (
                "target_table_antijoin_en",
                "Which members have no loans?",
                "SELECT m.name FROM members m WHERE NOT EXISTS (SELECT 1 FROM holds h WHERE h.member_id = m.id) ORDER BY m.name",
                "SELECT m.name FROM members m WHERE NOT EXISTS (SELECT 1 FROM loans l WHERE l.member_id = m.id) ORDER BY m.name",
                ("holds", "loans"),
                [["Naru Sol"]],
                [["Mina Park"]],
            ),
            (
                "target_table_antijoin_ko",
                "대출 기록이 한 건도 없는 회원의 이름을 구하라.",
                "SELECT m.name FROM members m WHERE NOT EXISTS (SELECT 1 FROM holds h WHERE h.member_id = m.id) ORDER BY m.name",
                "SELECT m.name FROM members m WHERE NOT EXISTS (SELECT 1 FROM loans l WHERE l.member_id = m.id) ORDER BY m.name",
                ("holds", "loans"),
                [["Naru Sol"]],
                [["Mina Park"]],
            ),
            # 4. join_path (EN + KO)
            (
                "join_path_en",
                "How many loans borrowed a copy from the Central branch?",
                "SELECT COUNT(*) FROM loans l JOIN members m ON m.id = l.member_id JOIN branches b ON b.id = m.home_branch_id WHERE b.name = 'Central'",
                "SELECT COUNT(*) FROM loans l JOIN copies c ON c.id = l.copy_id JOIN branches b ON b.id = c.branch_id WHERE b.name = 'Central'",
                ("members.home_branch_id", "copies.branch_id"),
                [[2]],
                [[3]],
            ),
            (
                "join_path_ko",
                "Central 지점의 사본을 빌린 대출은 몇 건인가?",
                "SELECT COUNT(*) FROM loans l JOIN members m ON m.id = l.member_id JOIN branches b ON b.id = m.home_branch_id WHERE b.name = 'Central'",
                "SELECT COUNT(*) FROM loans l JOIN copies c ON c.id = l.copy_id JOIN branches b ON b.id = c.branch_id WHERE b.name = 'Central'",
                ("members.home_branch_id", "copies.branch_id"),
                [[2]],
                [[3]],
            ),
            # 5. name_prefix (EN + KO, LIKE 'Naru%' collides across Naru Sol and Naru Song)
            (
                "name_prefix_en",
                "How many loans did Naru Sol borrow?",
                "SELECT COUNT(*) FROM loans l JOIN members m ON m.id = l.member_id WHERE m.name LIKE 'Naru%'",
                "SELECT COUNT(*) FROM loans l JOIN members m ON m.id = l.member_id WHERE m.name = 'Naru Sol'",
                ("LIKE 'Naru%'", "= 'Naru Sol'"),
                [[4]],
                [[2]],
            ),
            (
                "name_prefix_ko",
                "회원 Naru Sol이 빌린 대출은 몇 건인가?",
                "SELECT COUNT(*) FROM loans l JOIN members m ON m.id = l.member_id WHERE m.name LIKE 'Naru%'",
                "SELECT COUNT(*) FROM loans l JOIN members m ON m.id = l.member_id WHERE m.name = 'Naru Sol'",
                ("LIKE 'Naru%'", "= 'Naru Sol'"),
                [[4]],
                [[2]],
            ),
        ]

        for label, question, wrong_sql, right_sql, needles, wrong_rows, right_rows in pitfall_cases:
            for tool in ("validate_sql", "run_sql"):
                bad = await call(tool, datasource="knowledge", sql=wrong_sql, question=question)
                if tool == "validate_sql":
                    assert bad["valid"] is True and bad["errors"] == [], (label, tool, bad)
                    if label.startswith("name_prefix_"):
                        assert any("2 different values of members.name" in w for w in bad["warnings"]), (
                            label,
                            tool,
                            bad,
                        )
                else:
                    assert bad["rows"] == wrong_rows, (label, tool, bad)
                assert any(all(n in w for n in needles) for w in bad["warnings"]), (label, tool, needles, bad)

                good = await call(tool, datasource="knowledge", sql=right_sql, question=question)
                if tool == "validate_sql":
                    assert good["valid"] is True and good["errors"] == [], (label, tool, good)
                else:
                    assert good["rows"] == right_rows, (label, tool, good)
                assert good["warnings"] == [], (label, tool, good)

        # MOL-166 / OA-302 III->I re-extraction on live export_ontology from the library store
        # (duplicate ref columns `member: ref:Member` and `copy: ref:Copy` on Hold and Loan).
        exported_library = await call("export_ontology", datasource="knowledge", format="json")
        library_export_path = scratch / "library_export_reply.json"
        library_export_path.write_text(json.dumps(exported_library), encoding="utf-8")

    def oa_extract(*args):
        oa_bin = os.environ.get("OA_BIN")
        cmd = (
            [oa_bin, "extract", *args]
            if oa_bin
            else [
                "cargo",
                "run",
                "--locked",
                "--offline",
                "--quiet",
                "--bin",
                "ontology-anything",
                "--",
                "extract",
                *args,
            ]
        )
        out = subprocess.check_output(cmd, text=True)
        return json.loads(out)

    def snapshot_pg(doc, side):
        schema = doc.get("schema", {})
        ets = schema.get("entity_types", [])
        rts_raw = schema.get("relation_types", [])
        rels_raw = doc.get("relations", [])
        counts = (len(ets), len(rts_raw), len(rels_raw))
        rts = {(rt.get("name"), rt.get("source"), rt.get("target")) for rt in rts_raw}
        type_keys = {et.get("name"): list(et.get("keys") or []) for et in ets}
        ents = {}
        for e in doc.get("entities", []):
            etype = e.get("type")
            props = e.get("properties") or {}
            ks = type_keys.get(etype)
            if ks:
                kv = tuple(
                    (k, json.dumps(props.get(k), sort_keys=True, ensure_ascii=False))
                    for k in ks
                )
            elif props:
                kv = tuple(
                    (k, json.dumps(props[k], sort_keys=True, ensure_ascii=False))
                    for k in sorted(props)
                )
            else:
                kv = (("_id", json.dumps(e.get("id"), sort_keys=True, ensure_ascii=False)),)
            ents[e.get("id")] = (etype, kv)
        rels = Counter()
        for r in rels_raw:
            sid, tid = r.get("source_id"), r.get("target_id")
            src = ents.get(sid, (f"<missing-{side}>", sid))
            tgt = ents.get(tid, (f"<missing-{side}>", tid))
            rels[(r.get("type"), src, tgt)] += 1
        return counts, rts, rels

    library_reextracted = oa_extract(
        str(scratch / "library"),
        "--merge",
        "--offline",
        "-m",
        "strict",
        "--schema",
        str(library_export_path),
        "-f",
        "property_graph",
    )
    lib_cnt, lib_rts, lib_rels = snapshot_pg(library_reextracted, "library")
    assert lib_rts == {
        ("HOME_BRANCH", "Member", "Branch"),
        ("BRANCH", "Copy", "Branch"),
        ("MEMBER", "Hold", "Member"),
        ("COPY", "Hold", "Copy"),
        ("MEMBER_LOAN", "Loan", "Member"),
        ("COPY_LOAN", "Loan", "Copy"),
    }, lib_rts
    assert lib_cnt == (5, 6, 18), lib_cnt
    assert sum(lib_rels.values()) == 18, lib_rels

    # MOL-166 / OA-302 III->I re-extraction on schema-less induced `examples/team.csv`
    # ingested into a fresh store and exported via `export_ontology`.
    team_before = oa_extract("examples/team.csv", "--offline", "-f", "property_graph")
    team_aom = oa_extract("examples/team.csv", "--offline", "-f", "auto_ontology_mcp")
    team_home = scratch / "store_team_iii_to_i"
    team_settings = replace(
        Settings.from_env(),
        home=team_home,
        store_path=team_home / "ontology.db",
        vault=None,
        token=None,
        semantic_search=False,
    )
    async with Client(build_server(team_settings)) as team_client:
        async def call(tool, **args):
            response = await team_client.call_tool(tool, args)
            return json.loads(response.content[0].text)

        await call("ingest_ontology_anything", payload=json.dumps(team_aom))
        exported_team = await call("export_ontology", datasource="knowledge", format="json")

    team_export_path = scratch / "team_export_reply.json"
    team_export_path.write_text(json.dumps(exported_team), encoding="utf-8")
    team_after = oa_extract(
        "examples/team.csv",
        "--offline",
        "--schema",
        str(team_export_path),
        "-f",
        "property_graph",
    )
    b_cnt, b_rts, b_rels = snapshot_pg(team_before, "before")
    a_cnt, a_rts, a_rels = snapshot_pg(team_after, "after")
    assert b_cnt == (3, 2, 8), b_cnt
    assert all(y >= x for x, y in zip(b_cnt, a_cnt)), (b_cnt, a_cnt)
    assert not (b_rts - a_rts), (b_rts, a_rts)
    assert not (b_rels - a_rels), (b_rels, a_rels)

    # OA-304 / issue #282 I->III->I: relation rules (reflexive, irreflexive, asymmetric,
    # property_chain) and declared iri, same_as, subclass_of and disjoint_with of relation
    # types from a concrete entity type ride on the source Term's ontology.constraints,
    # survive the store's export_ontology, and come back under --schema. Only the `*`-source
    # relation's rule and iri stay reported as lost.
    rules_schema = scratch / "relation_rules.schema.yaml"
    rules_schema.write_text(
        """entity_types:
  - {name: Staff, properties: {name: {type: string, required: true}}, keys: [name]}
  - {name: Employee, subclass_of: Staff, properties: {name: {type: string, required: true}, title: {type: string}}, keys: [name]}
  - {name: Product, properties: {name: {type: string, required: true}}, keys: [name]}
  - {name: Team, properties: {name: {type: string, required: true}}, keys: [name]}
relation_types:
  - {name: WORKS_WITH, source: Employee, target: Employee, iri: "https://example.org/worksWith", same_as: ["http://xmlns.com/foaf/0.1/knows"], subclass_of: RELATED_TO, disjoint_with: [MENTORS]}
  - {name: MENTORS, source: Employee, target: Employee}
  - {name: MANAGES, source: Employee, target: Product, cardinality: one_to_one}
  - {name: MEMBER_OF, source: Employee, target: Team, cardinality: many_to_one}
  - {name: BUILT_BY, source: Product, target: Team, cardinality: many_to_one}
  - {name: RELATED_TO, source: "*", target: "*"}
  - {name: LOCATED_IN, source: "*", target: Team, iri: "https://example.org/locatedIn"}
constraints:
  - {kind: irreflexive, target: MANAGES}
  - {kind: asymmetric, target: MENTORS}
  - {kind: reflexive, target: WORKS_WITH}
  - {kind: property_chain, target: BUILT_BY, params: {chain: [MANAGES, BUILT_BY]}}
  - {kind: asymmetric, target: LOCATED_IN}
""",
        encoding="utf-8",
    )
    group_b = "tests/fixtures/property_graph/team.csv"
    strict = ("--offline", "-m", "strict", "--schema")

    def relation_rules(doc):
        schema = doc["schema"]
        rts = {
            (
                rt["name"],
                rt["source"],
                rt["target"],
                rt.get("iri") if rt.get("iri_source") != "builtin" else None,
                tuple(rt.get("same_as") or []),
                rt.get("subclass_of"),
                tuple(rt.get("disjoint_with") or []),
            )
            for rt in schema["relation_types"]
            if rt["source"] != "*"
        }
        kinds = {"reflexive", "irreflexive", "asymmetric", "property_chain"}
        rules = {
            (c["kind"], c["target"], json.dumps(c.get("params"), sort_keys=True))
            for c in schema.get("constraints") or []
            if c["kind"] in kinds
        }
        return rts, rules

    rules_before = oa_extract(group_b, *strict, str(rules_schema), "-f", "property_graph")
    rules_aom = oa_extract(group_b, *strict, str(rules_schema), "-f", "auto_ontology_mcp")
    lost = [w for w in rules_aom["meta"]["warnings"] if "the store keeps no" in w]
    assert any(w.endswith("constraints (1): asymmetric LOCATED_IN") for w in lost), lost
    assert any("disjoint_with (1): LOCATED_IN iri" in w for w in lost), lost
    rules_home = scratch / "store_relation_rules"
    rules_settings = replace(
        Settings.from_env(),
        home=rules_home,
        store_path=rules_home / "ontology.db",
        vault=None,
        token=None,
        semantic_search=False,
    )
    async with Client(build_server(rules_settings)) as rules_client:
        async def call(tool, **args):
            response = await rules_client.call_tool(tool, args)
            return json.loads(response.content[0].text)

        rules_reply = await call("ingest_ontology_anything", payload=json.dumps(rules_aom))
        # AOM-308: the reply's `warnings` carry the `auto_ontology_mcp:` lines of `meta.warnings`.
        assert any(
            w.startswith("auto_ontology_mcp: the store keeps no constraints (1)")
            for w in rules_reply.get("warnings", [])
        ), rules_reply
        exported_rules = await call("export_ontology", datasource="knowledge", format="json")
    rules_export_path = scratch / "relation_rules_export_reply.json"
    rules_export_path.write_text(json.dumps(exported_rules), encoding="utf-8")
    rules_after = oa_extract(group_b, *strict, str(rules_export_path), "-f", "property_graph")
    b_rts, b_rules = relation_rules(rules_before)
    a_rts, a_rules = relation_rules(rules_after)
    assert a_rules == {r for r in b_rules if r[1] != "LOCATED_IN"}, (b_rules, a_rules)
    keep = {rt[0] for rt in b_rts}
    assert {rt[:3] + rt[4:] for rt in b_rts} <= {rt[:3] + rt[4:] for rt in a_rts if rt[0] in keep}, (b_rts, a_rts)
    works_with = [rt for rt in a_rts if rt[0] == "WORKS_WITH"]
    assert works_with == [
        ("WORKS_WITH", "Employee", "Employee", "https://example.org/worksWith",
         ("http://xmlns.com/foaf/0.1/knows",), "RELATED_TO", ("MENTORS",))
    ], works_with
    assert any(
        rt["name"] == "RELATED_TO" and rt["source"] == "*" and rt["target"] == "*"
        for rt in rules_after["schema"]["relation_types"]
    ), rules_after["schema"]["relation_types"]

    # AOM-299: an example query saved in the store comes back through `export_ontology` and
    # `--schema` as `schema.saved_queries`, and `validate_sql` on that same SQL grounds it as
    # `executed`. Our fingerprint hashes the whitespace-collapsed SQL; AOM hashes the sqlglot
    # canonical form when the SQL parses, so the two are not compared.
    saved_home = scratch / "store_saved_queries"
    saved_settings = replace(
        Settings.from_env(),
        home=saved_home,
        store_path=saved_home / "ontology.db",
        vault=None,
        token=None,
        semantic_search=False,
    )
    question = "Which repairs are on file?"
    saved_sql = "SELECT name FROM repairs ORDER BY name"
    async with Client(build_server(saved_settings)) as saved_client:
        async def call(tool, **args):
            response = await saved_client.call_tool(tool, args)
            return json.loads(response.content[0].text)

        await call("ingest_ontology_anything", payload=(scratch / "repairs.json").read_text())
        await call("save_example_query", question=question, sql=saved_sql, datasource="knowledge")
        exported = await call("export_ontology", datasource="knowledge", format="json")
        export_path = scratch / "saved_queries_export_reply.json"
        export_path.write_text(json.dumps(exported), encoding="utf-8")
        pg = oa_extract("tests/fixtures/aom/repairs.csv", "-m", "strict", "--schema", str(export_path),
                        "-f", "property_graph")
        saved = pg["schema"].get("saved_queries")
        assert [(q["source"], q["name"], q["sql"]) for q in saved or []] == [
            ("example_query", question, saved_sql)
        ], pg["schema"]
        result = await call("validate_sql", datasource="knowledge", sql=saved[0]["sql"])
        grounded = result["grounding"]["saved_queries"]
        assert grounded and grounded[0]["stage"] == "executed", result["grounding"]
        assert grounded[0]["source"] == "example_query", grounded
        print(f"saved query ok: stage={grounded[0]['stage']} aom_fingerprint={grounded[0]['fingerprint']} "
              f"oa_fingerprint={saved[0]['fingerprint']}")

    # AOM-308: saved queries have no tool argument, so the output lists them in
    # `meta.warnings`, and `ingest_ontology_anything` hands that line back in its reply.
    orders_csv = scratch / "orders.csv"
    orders_csv.write_text("order_id,amount\nO-1,120\nO-2,40\n", encoding="utf-8")
    orders_aom = oa_extract(str(orders_csv), "--offline", "-m", "strict", "--schema",
                            "tests/fixtures/aom/export_with_saved_queries.json", "-f", "auto_ontology_mcp")
    loss_home = scratch / "store_saved_query_loss"
    loss_settings = replace(
        Settings.from_env(),
        home=loss_home,
        store_path=loss_home / "ontology.db",
        vault=None,
        token=None,
        semantic_search=False,
    )
    async with Client(build_server(loss_settings)) as loss_client:
        response = await loss_client.call_tool("ingest_ontology_anything", {"payload": json.dumps(orders_aom)})
        reply = json.loads(response.content[0].text)
    copied = [w for w in reply.get("warnings", []) if w.startswith("auto_ontology_mcp:")]
    expected = [w for w in orders_aom["meta"]["warnings"] if w.startswith("auto_ontology_mcp:")]
    assert copied == [w[:500] for w in expected][:20], (copied, expected)
    assert any(w.startswith("auto_ontology_mcp: the store keeps no saved queries (2)") for w in copied), copied
    print(f"store-loss warnings ok: {len(copied)} line(s) copied by ingest_ontology_anything")


if __name__ == "__main__":
    asyncio.run(check(Path(sys.argv[1])))
