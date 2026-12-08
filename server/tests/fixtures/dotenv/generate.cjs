// Writes the *.txt inputs and expected.json next to this file by running real Node dotenv.
// Usage (outside the repo): npm i dotenv@17.4.2 && NODE_PATH=<dir>/node_modules node generate.cjs
const fs = require('fs');
const path = require('path');
const dotenv = require('dotenv');
const cases = {
  expansion_unquoted: 'A=base\nB=$A\nC=${A}\nD=x$A-${A}y\nHOME_REF=$HOME\n',
  expansion_single: "A=base\nB='$A'\nC='${A}'\n",
  expansion_double: 'A=base\nB="$A"\nC="${A}"\nD="pre-${A}-post"\n',
  expansion_backtick: 'A=base\nB=`$A`\nC=`${A}`\n',
  escapes: 'A="line1\\nline2"\nB=\'line1\\nline2\'\nC=line1\\nline2\nD="a\\rb"\nE=`a\\nb`\nF="a\\\\nb"\n',
  inline_comments: 'A=value # comment\nB=value#notcomment\nC="quoted # kept" # trailing\nD=\'q # k\'#c\nE= # only comment\n# full line\n  # indented comment\nF=1\n',
  export_prefix: 'export A=1\nexport   B=two\nexportC=3\nexport export=4\n',
  empty_values: 'A=\nB=""\nC=\'\'\nD=   \nE=\nF=x\n',
  whitespace: '  A  =  spaced  \nB=\t tab\t \n   C=lead\nD = "  keep inner  "\nE=a b  c\n',
  duplicates: 'A=first\nB=1\nA=second\nA="third"\n',
  multiline: 'A="line1\nline2\nline3"\nB=\'x\ny\'\nC=`p\nq`\nD=after\n',
  crlf: 'A=1\r\nB="two"\r\nC=3 # c\r\nD="x\r\ny"\r\n',
  colon_separator: 'A: colon\nB:nospace\nC : spaced\nD=a:b\n',
  odd_keys: 'a.b=1\nA-B=2\n1ABC=3\nüber=4\nA B=5\n=novalue\n',
  mixed_quotes: 'A="it\'s"\nB=\'say "hi"\'\nC="esc \\" quote"\nD=\'esc \\\' quote\'\nE="unterminated\nF=ok\n',
  quote_edges: 'A="x"y\nB=x"y"\nC="a" # c "d"\nD=  "  padded  "  \nE=\'\'\'\n',
  url_and_symbols: 'U=https://example.com/a?b=c&d=e#frag\nP=pa$$word\nQ=a=b=c\nR=50%\nS=\\path\\to\n',
};
const dir = __dirname;
const expected = {};
for (const [name, text] of Object.entries(cases)) {
  fs.writeFileSync(path.join(dir, `${name}.txt`), text);
  expected[name] = dotenv.parse(fs.readFileSync(path.join(dir, `${name}.txt`)));
}
fs.writeFileSync(path.join(dir, 'expected.json'), JSON.stringify({ dotenv: require('dotenv/package.json').version, cases: expected }, null, 2) + '\n');
