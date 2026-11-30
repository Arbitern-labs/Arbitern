const fs = require('node:fs');
const vm = require('node:vm');
const v8 = require('node:v8');
v8.setFlagsFromString('--no-lazy --no-flush-bytecode');
const data=fs.readFileSync(process.argv[2]);
const dummy=new vm.Script('"x"').createCachedData();
console.log('headers', data.subarray(0,28).toString('hex'), dummy.subarray(0,28).toString('hex'));
dummy.subarray(12,16).copy(data,12);
const script=new vm.Script('"'+'\u200b'.repeat(data.readUInt32LE(8)-2)+'"',{cachedData:data,filename:'astro-inspect'});
console.log('rejected',script.cachedDataRejected);
if(script.cachedDataRejected)process.exit(1);
const context=vm.createContext({});
const wrapper=script.runInContext(context,{timeout:1000});
console.log('wrapper',typeof wrapper);
%DebugPrint(wrapper);
%DisassembleFunction(wrapper);
for (;;) {
 fs.writeSync(1,'\nREADY\n');
 let line=''; const b=Buffer.alloc(1);
 while(fs.readSync(0,b,0,1,null) && b[0]!==10)line+=b.toString();
 if(!line || line==='quit')break;
 %DebugPrintPtr(Number(line));
}
