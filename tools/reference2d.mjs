import {lstat,readdir,readFile} from 'node:fs/promises'
import {basename,join,resolve} from 'node:path'
import {pathToFileURL} from 'node:url'

function hasMod(ts,node,kind){
  return !!node.modifiers?.some(m=>m.kind===kind)
}

function isPrivateMember(ts,member){
  if(hasMod(ts,member,ts.SyntaxKind.PrivateKeyword))return true
  if(hasMod(ts,member,ts.SyntaxKind.ProtectedKeyword))return true
  const name=member.name
  return !!name&&ts.isPrivateIdentifier(name)
}

function print(ts,printer,sf,node){
  return printer.printNode(ts.EmitHint.Unspecified,node,sf).replace(/\s+/g,' ').trim()
}

function callableType(ts,type){
  if(!type)return false
  if(ts.isFunctionTypeNode(type)||ts.isConstructorTypeNode(type))return true
  if(ts.isParenthesizedTypeNode(type))return callableType(ts,type.type)
  if(ts.isUnionTypeNode(type)||ts.isIntersectionTypeNode(type))
    return type.types.some(t=>callableType(ts,t))
  return false
}

function membersOf(ts,type){
  if(!type)return null
  if(ts.isTypeLiteralNode(type))return type.members
  if(ts.isParenthesizedTypeNode(type))return membersOf(ts,type.type)
  return null
}

function methodLines(ts,printer,sf,members){
  if(!members)return []
  const lines=[]
  for(const member of members){
    if(isPrivateMember(ts,member))continue
    if(ts.isMethodSignature(member)||ts.isMethodDeclaration(member)||ts.isConstructSignatureDeclaration(member)||ts.isCallSignatureDeclaration(member)||ts.isConstructorDeclaration(member)){
      lines.push(print(ts,printer,sf,member))
      continue
    }
    if((ts.isPropertySignature(member)||ts.isPropertyDeclaration(member))&&callableType(ts,member.type))
      lines.push(print(ts,printer,sf,member))
  }
  return lines
}

function pushExport(ts,printer,sf,items,node,methods){
  items.push({sig:print(ts,printer,sf,node),methods})
}

function collect(ts,printer,sf){
  const items=[]
  for(const stmt of sf.statements){
    if(ts.isExportAssignment(stmt)&&!stmt.isExportEquals){
      items.push({sig:'export default '+print(ts,printer,sf,stmt.expression),methods:[]})
      continue
    }
    if(!hasMod(ts,stmt,ts.SyntaxKind.ExportKeyword))continue
    if(ts.isFunctionDeclaration(stmt)&&stmt.name){
      const methods=methodLines(ts,printer,sf,membersOf(ts,stmt.type))
      pushExport(ts,printer,sf,items,stmt,methods)
      continue
    }
    if(ts.isClassDeclaration(stmt)&&stmt.name){
      pushExport(ts,printer,sf,items,stmt,methodLines(ts,printer,sf,stmt.members))
      continue
    }
    if(ts.isInterfaceDeclaration(stmt)){
      pushExport(ts,printer,sf,items,stmt,methodLines(ts,printer,sf,stmt.members))
      continue
    }
    if(ts.isTypeAliasDeclaration(stmt)){
      pushExport(ts,printer,sf,items,stmt,methodLines(ts,printer,sf,membersOf(ts,stmt.type)))
      continue
    }
    if(ts.isEnumDeclaration(stmt)||ts.isModuleDeclaration(stmt)){
      pushExport(ts,printer,sf,items,stmt,[])
      continue
    }
    if(ts.isVariableStatement(stmt)){
      for(const decl of stmt.declarationList.declarations){
        const kind=stmt.declarationList.flags&ts.NodeFlags.Const?'const'
          :stmt.declarationList.flags&ts.NodeFlags.Let?'let':'var'
        items.push({
          sig:`export ${kind} ${print(ts,printer,sf,decl)}`,
          methods:methodLines(ts,printer,sf,membersOf(ts,decl.type)),
        })
      }
    }
  }
  return items
}

function renderModule(name,items){
  const lines=[`## ${name}`,'']
  for(const {sig,methods} of items){
    lines.push(`- \`${sig}\``)
    for(const method of methods)lines.push(`  - \`${method}\``)
  }
  if(!items.length)lines.push('_No public exports._')
  lines.push('')
  return lines
}

export async function reference2d(root,section='2d'){
  if(!['2d','gameplay'].includes(section))throw Error('Unknown reference section')
  if(typeof root!=='string'||!root)throw Error('Expected a generated directory')
  const dir=join(resolve(root),section)
  let st
  try{st=await lstat(dir)}catch(e){
    if(e.code==='ENOENT')throw Error('Expected '+section+'/ under '+resolve(root))
    throw e
  }
  if(st.isSymbolicLink())throw Error('Symlinks are unsupported')
  if(!st.isDirectory())throw Error('Expected 2d/ directory under '+resolve(root))
  const ts=await import('typescript')
  const printer=ts.createPrinter({removeComments:true,newLine:ts.NewLineKind.LineFeed})
  const files=(await readdir(dir)).filter(f=>f.endsWith('.d.mts')).sort((a,b)=>a.localeCompare(b))
  const out=['# '+section+' API reference','']
  for(const file of files){
    const path=join(dir,file)
    if((await lstat(path)).isSymbolicLink())throw Error('Symlinks are unsupported: '+file)
    const text=await readFile(path,'utf8')
    const sf=ts.createSourceFile(path,text,ts.ScriptTarget.Latest,true,ts.ScriptKind.TS)
    const name=section+'/'+basename(file,'.d.mts')
    out.push(...renderModule(name,collect(ts,printer,sf)))
  }
  return out.join('\n').replace(/\n+$/,'\n')
}

async function main(argv){
  const root=argv[0]
  if(!root||argv.length>2)
    throw Error('Usage: bun tools/reference2d.mjs <generated-dir> [2d or gameplay]')
  process.stdout.write(await reference2d(root,argv[1]))
}

if(process.argv[1]&&pathToFileURL(resolve(process.argv[1])).href===import.meta.url){
  main(process.argv.slice(2)).catch(error=>{
    process.stderr.write(String(error?.stack||error)+'\n')
    process.exitCode=1
  })
}
