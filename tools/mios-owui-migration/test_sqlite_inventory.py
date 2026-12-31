# AI-hint: Synthetic SQLite fixtures checking the read-only Open WebUI inventory: stale grant principals rejected, counts only.
import hashlib
from contextlib import closing
from pathlib import Path
import sqlite3
import tempfile
import unittest

from sqlite_inventory import read_inventory

SCHEMA = """
create table "user"(id text);
create table "group"(id text);
create table knowledge_directory(id text);
create table access_grant(resource_type,resource_id,principal_type,principal_id,permission);
create table tool(id,user_id,name,content,specs,meta,valves,version_id,is_active);
create table model(id,user_id,base_model_id,name,params,meta,is_active,version_id);
create table function(id,user_id,name,type,content,meta,valves,is_active,is_global,version_id);
create table knowledge(id,user_id,name,description,meta,data);
create table knowledge_file(file_id,knowledge_id,user_id,directory_id);
create table file(id,user_id,filename,hash,data,meta);
insert into "user" values ('owner'),('member');
insert into tool values ('terminal','owner','Terminal','tool implementation',null,null,
                         '{"private":"fixture secret"}',null,1);
insert into access_grant values ('tool','terminal','user','member','read');
insert into knowledge values ('docs','owner','Docs',null,null,null);
insert into knowledge_file values ('doc','docs','owner',null);
insert into file values ('upload','member','notes',null,null,null);
"""


class InventoryTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.db = Path(self.temp.name) / "webui.db"
        with closing(sqlite3.connect(self.db)) as c, c:
            c.executescript(SCHEMA)
            c.execute("insert into file values ('doc','owner','policy.md',?,?,null)",
                      (hashlib.sha256(b"hello").hexdigest(), '{"content":"hello"}'))
        self.ids = {"owner":"canonical-owner", "member":"canonical-member"}

    def test_counts_mapped_grant_and_no_secret_values(self):
        rows, counts = read_inventory(self.db,self.ids,b"k"*32)
        self.assertEqual(counts["knowledge_file"],1)
        self.assertEqual(counts["uploads_need_separate_audit"],1)
        self.assertEqual(rows["tool","terminal"][2],{("user","canonical-member","read")})
        self.assertNotIn("fixture secret",repr(rows))
        self.assertEqual(counts["explicit_grants"],1)

    def test_missing_grantee_blocks_instead_of_widening(self):
        with closing(sqlite3.connect(self.db)) as c, c:
            c.execute("update access_grant set principal_id='missing'")
        with self.assertRaisesRegex(ValueError,"unknown grant principal"):
            read_inventory(self.db,self.ids,b"k"*32)

    def test_mismatched_cached_text_blocks(self):
        with closing(sqlite3.connect(self.db)) as c, c:
            c.execute("update file set data='{}' where id='doc'")
        with self.assertRaisesRegex(ValueError,"mismatched cached"):
            read_inventory(self.db,self.ids,b"k"*32)

    def test_noninjective_account_map_blocks(self):
        with self.assertRaisesRegex(ValueError,"ambiguous"):
            read_inventory(self.db,{"owner":"same","member":"same"},b"k"*32)

    def test_unsupported_acl_resource_blocks(self):
        with closing(sqlite3.connect(self.db)) as c, c:
            c.execute("update access_grant set resource_type='other'")
        with self.assertRaisesRegex(ValueError,"unsupported resource grant"):
            read_inventory(self.db,self.ids,b"k"*32)


if __name__ == "__main__":
    unittest.main()
