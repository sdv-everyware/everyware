// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

// The audience page alone in one file: Join works, a tap switches night and day.
import { readFileSync, writeFileSync } from 'node:fs';
const page = readFileSync(new URL('../public/index.html', import.meta.url), 'utf8');
const preview = page.replace('const PREVIEW = false;', 'const PREVIEW = true;');
if (preview === page) throw new Error('no PREVIEW line in the page');
writeFileSync(process.argv[2], preview);
