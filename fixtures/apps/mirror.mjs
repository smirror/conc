// Refresh a local copy of an HTTP resource, keeping the last complete download.
import { once } from 'node:events';
import { open, readFile, rename, rm } from 'node:fs/promises';
import { get } from 'node:http';
import { pipeline } from 'node:stream/promises';

async function mirror(urlFile, output) {
    const url = (await readFile(urlFile, 'utf8')).trim();
    const [response] = await once(get(url), 'response');
    if (response.statusCode !== 200) {
        response.destroy();
        throw new Error(`HTTP ${response.statusCode}`);
    }
    const partial = `${output}.part`;
    const file = (await open(partial, 'wx')).createWriteStream();
    try {
        await pipeline(response, file);
        await rename(partial, output);
        console.log(`downloaded ${file.bytesWritten} bytes`);
    } finally {
        await rm(partial, { force: true });
    }
}

if (process.argv.length !== 4) {
    console.error('usage: node mirror.mjs URL_FILE OUTPUT');
    process.exitCode = 1;
} else {
    mirror(...process.argv.slice(2)).catch(error => {
        console.error(`mirror: ${error.code ?? error.message}`);
        process.exitCode = 1;
    });
}
