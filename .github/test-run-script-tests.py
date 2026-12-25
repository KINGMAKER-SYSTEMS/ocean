import contextlib
import importlib.util
import io
import pathlib
import subprocess
import unittest
import unittest.mock

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('runner', HERE / 'run-script-tests.py')
runner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runner)
FILES = subprocess.run(['git', 'ls-files'], cwd=HERE.parent, check=True, stdout=subprocess.PIPE, text=True).stdout.split('\n')


class ScriptTests(unittest.TestCase):
    def test_every_script_test_in_git_is_listed(self):
        self.assertEqual(runner.problems(FILES), [])

    def test_an_unlisted_test_and_a_deleted_one_are_named(self):
        for name in ('tools/test_new.py', 'tools/test-new.sh', 'tools/new.test.mjs'):
            self.assertEqual(runner.problems([*FILES, name]), [f'{name}: not listed in .github/run-script-tests.py'])
        gone = 'tools/oceanmesh/test_oceanmesh.py'
        self.assertEqual(runner.problems([file for file in FILES if file != gone]),
                         [f'{gone}: listed in .github/run-script-tests.py, but not in Git'])

    def test_one_failed_test_or_unlisted_file_fails_the_run(self):
        def status(command, wrong=()):
            with unittest.mock.patch.dict(runner.GROUPS, {'x': f'. true\n. {command}'}), \
                    unittest.mock.patch.object(runner, 'problems', return_value=wrong), \
                    contextlib.redirect_stdout(io.StringIO()):
                return runner.main(['x'])
        self.assertEqual(status('true'), 0)
        self.assertEqual(status('false'), 1)
        self.assertEqual(status('true', ['unlisted']), 1)


if __name__ == '__main__':
    unittest.main()
