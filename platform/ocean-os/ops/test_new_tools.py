"""Every tool of the source code is in docs/new-tools.toml: among those from before, or with a row of its own."""
import datetime
import pathlib
import re
import unittest

import ocean_week

CRATES = pathlib.Path(__file__).resolve().parent.parent / 'crates'

# The part of a file that only tests see, as rustfmt lays it out.
IN_TESTS = re.compile(r'^#\[cfg\([^\n]*\btest\b[^\n]*\)\]\n(?:#\[[^\n]*\]\n)*[^\n;]*\{\n.*?^\}\n', re.M | re.S)
CONSTANT = re.compile(r'const (\w+): &(?:\'static )?str\s*=\s*"([^"]*)";')
TOOL = re.compile(r'^( *)impl (?:\w+::)*AgentTool for (\w+)(.*?)^\1\}\n', re.M | re.S)
NAME = re.compile(r'^( *)fn name\(&self\) -> &(?:\'static )?str \{\n(.*?)^\1\}\n', re.M | re.S)
# The loop of a turn answers these itself.
OF_THE_LOOP = re.compile(r'\bTool \{\s+name: ([A-Z_]+)\.into\(\)')
# Tools whose name is a field: how the table that it is from has it.
IN_A_TABLE = {'DeviceTool': r'^        name: "(\w+)",$', 'FloorLever': r'^    \(\s*"(\w+)",'}
# These stand for another tool, or for one that somebody connected to Ocean.
FROM_ELSEWHERE = {'McpTool', 'PluginAgentTool', 'ReadingShell', 'RecordedTool', 'SpillingTool'}


def tools_in(sources):
    """The names of the tools that the files make, and what has a name that this test cannot find."""
    sources = [IN_TESTS.sub('', source) for source in sources]
    constants = {}
    for source in sources:
        for name, value in CONSTANT.findall(source):
            constants.setdefault(name, set()).add(value)
    names, unknown = set(), set()
    for source in sources:
        here = {name: {value} for name, value in CONSTANT.findall(source)}
        for name, short in re.findall(r'\b([A-Z_]+) as ([A-Z_]+)\b', source):
            here[short] = constants.get(name, set())
        found = [(name, name) for name in OF_THE_LOOP.findall(source)]
        for _, tool, code in TOOL.findall(source):
            body = NAME.search(code)
            found.append((tool, body[2] if body else ''))
        for tool, body in found:
            if tool in FROM_ELSEWHERE:
                continue
            if tool in IN_A_TABLE:
                of_tool = set(re.findall(IN_A_TABLE[tool], source, re.M))
            else:
                of_tool = set(re.findall(r'"(\w+)"', body))
            for name in re.findall(r'\b[A-Z][A-Z0-9_]+\b', body):
                of_tool |= here.get(name) or constants.get(name, set())
            names |= of_tool
            if not of_tool:
                unknown.add(tool)
    return names, unknown


class NewToolsTest(unittest.TestCase):
    def test_every_tool_of_the_source_code_is_in_the_file(self):
        names, unknown = tools_in([file.read_text() for file in CRATES.glob('*/src/**/*.rs')
                                   if 'tests' not in file.parts and file.stem != 'tests'])
        self.assertFalse(unknown, 'say in this test where their names are')
        self.assertFalse(names - ocean_week.TOOLS, 'a new tool needs a row in docs/new-tools.toml')
        self.assertFalse({row['name'] for row in ocean_week.NEW_TOOLS} - names, 'no such tool: take its row out')

    def test_the_tools_from_before_stay_as_they_were(self):
        self.assertEqual(len(ocean_week.OLD_TOOLS), 109, 'a new tool gets a row and is not put among the old ones')

    def test_a_row_says_what_the_count_needs(self):
        table = (CRATES / 'ocean-core/src/clients.rs').read_text()
        clients = set(re.findall(r'^    Client \{ name: "([^"]+)"', table, re.M))
        names = [*ocean_week.OLD_TOOLS, *(row['name'] for row in ocean_week.NEW_TOOLS)]
        self.assertEqual(len(names), len(set(names)))
        for row in ocean_week.NEW_TOOLS:
            with self.subTest(row['name']):
                self.assertEqual(set(row), {'name', 'since', 'clients', 'uses_per_week'})
                self.assertEqual(datetime.date.fromisoformat(row['since']).isoformat(), row['since'])
                self.assertTrue(row['clients'] and clients.issuperset(row['clients']), row['clients'])
                self.assertGreater(row['uses_per_week'], 0)

    def test_the_file_is_toml(self):
        import tomllib  # Since Python 3.11. The count itself does without it.
        rows = '\n[[tool]]\nname = "wait"\nclients = ["tui", "cli"]\nuses_per_week = 5\n'
        for text in (ocean_week.NEW_TOOLS_FILE.read_text(), ocean_week.NEW_TOOLS_FILE.read_text() + rows * 2):
            read = tomllib.loads(text)
            self.assertEqual(ocean_week.tools_of_ocean(text), (read['before'], read.get('tool', [])))

    def test_each_way_to_name_a_tool_is_found(self):
        def tool(name, body, indent=''):
            lines = (f'impl AgentTool for {name} {{', '    fn label(&self) -> &str {', '        "Label"', '    }',
                     '    fn name(&self) -> &str {', f'        {body}', '    }', '}')
            return '#[async_trait]\n' + ''.join(f'{indent}{line}\n' for line in lines)

        names, unknown = tools_in([
            tool('Plain', '"plain"') + tool('Both', 'if self.edits { "one" } else { "two" }'),
            'const NAME: &str = "constant";\n' + tool('Constant', 'NAME'),
            'pub const FAR: &str = "far";\nconst NAME: &str = "no_tool";\n',
            'use crate::{FAR as NEAR, other};\n' + tool('Imported', 'NEAR') + tool('Field', 'self.name'),
            tool('DeviceTool', 'self.spec.name') + '    Spec {\n        name: "in_a_table",\n    },\n',
            'let tool = ocean_protocol::Tool {\n    name: FAR.into(),\n};\n' + tool('McpTool', '&self.name'),
            'impl ocean_runtime::AgentTool for Strange {\n    names!();\n}\n',
            '#[cfg(test)]\nmod tests {\n' + tool('Fake', '"fake"', '    ') + '}\n' + tool('After', '"after"'),
        ])
        self.assertEqual(names, {'plain', 'one', 'two', 'constant', 'far', 'in_a_table', 'after'})
        self.assertEqual(unknown, {'Field', 'Strange'})


if __name__ == '__main__':
    unittest.main()
