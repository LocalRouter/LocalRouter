// A stand-in for a Bitwarden server with one made-up account, for the test of
// the real `bw` in `real_bw.rs`: node bitwarden-server.mjs <folder> [steps|device]
// The folder has cert.pem and key.pem. Prints its port.
import https from 'node:https'; import fs from 'node:fs'; import c from 'node:crypto'
const base=()=>'https://localhost:'+server.address().port
const email='me@example.com', password='made up master password', iterations=600000
const [,,dir,asks]=process.argv, TWO=asks==='steps'
const b64=b=>Buffer.from(b).toString('base64')
const master=c.pbkdf2Sync(password,email,iterations,32,'sha256')
const hash=b64(c.pbkdf2Sync(master,password,1,32,'sha256'))
const expand=(k,info)=>c.createHmac('sha256',k).update(info).update(Buffer.from([1])).digest()
const stretched=Buffer.concat([expand(master,'enc'),expand(master,'mac')])
const enc=(key,data)=>{const iv=c.randomBytes(16);const a=c.createCipheriv('aes-256-cbc',key.subarray(0,32),iv);const ct=Buffer.concat([a.update(data),a.final()]);const mac=c.createHmac('sha256',key.subarray(32)).update(iv).update(ct).digest();return `2.${b64(iv)}|${b64(ct)}|${b64(mac)}`}
const userKey=c.randomBytes(64)
const rsa=c.generateKeyPairSync('rsa',{modulusLength:2048,publicKeyEncoding:{type:'spki',format:'der'},privateKeyEncoding:{type:'pkcs8',format:'der'}})
const e=t=>t==null?null:enc(userKey,Buffer.from(t))
const Key=enc(stretched,userKey), PrivateKey=enc(userKey,rsa.privateKey)
const AccountKeys={publicKeyEncryptionKeyPair:{wrappedPrivateKey:PrivateKey,publicKey:b64(rsa.publicKey),signedPublicKey:null},signatureKeyPair:null,securityState:null}
const uid=c.randomUUID(), folder=c.randomUUID(), now=new Date().toISOString()
const cipher=()=>({organizationId:null,folderId:null,favorite:false,reprompt:0,edit:true,viewPassword:true,permissions:{delete:true,restore:true},organizationUseTotp:false,collectionIds:[],creationDate:now,revisionDate:now,deletedDate:null,archivedDate:null,key:null,attachments:null,passwordHistory:null,fields:null,notes:null,login:null,card:null,identity:null,secureNote:null,sshKey:null,object:'cipherDetails'})
const ciphers=[
 {...cipher(),id:c.randomUUID(),type:1,name:e('Mail'),folderId:folder,notes:e('recovery words: alpha beta gamma'),login:{username:e('me'),password:e('Tr0ub4dor&3-made-up'),totp:e('JBSWY3DPEHPK3PXP'),uri:e('https://mail.example.com'),uris:[{uri:e('https://mail.example.com'),match:null,uriChecksum:null}],passwordRevisionDate:null,autofillOnPageLoad:null,fido2Credentials:[{credentialId:e('made-up-credential'),keyType:e('public-key'),keyAlgorithm:e('ECDSA'),keyCurve:e('P-256'),keyValue:e('made-up-passkey'),rpId:e('mail.example.com'),rpName:e('Mail'),userHandle:e('aGk'),userName:e('me'),userDisplayName:e('Me'),counter:e('0'),discoverable:e('true'),creationDate:now}]},fields:[{type:0,name:e('plan'),value:e('family'),linkedId:null},{type:1,name:e('pin'),value:e('made-up-hidden-42'),linkedId:null}],passwordHistory:[{password:e('older-made-up-pw'),lastUsedDate:now}]},
 {...cipher(),id:c.randomUUID(),type:2,name:e('Deploy note'),notes:e('token made-up-note-token-9931'),secureNote:{type:0}},
 {...cipher(),id:c.randomUUID(),type:3,name:e('Visa'),card:{cardholderName:e('M E'),brand:e('Visa'),number:e('4111111111111111'),expMonth:e('4'),expYear:e('2031'),code:e('123')}},
 {...cipher(),id:c.randomUUID(),type:5,name:e('Server key'),sshKey:{privateKey:e('-----BEGIN OPENSSH PRIVATE KEY-----\nmadeup\n-----END OPENSSH PRIVATE KEY-----'),publicKey:e('ssh-ed25519 AAAA made-up'),keyFingerprint:e('SHA256:made-up')}},
]
const unlock={kdf:{kdfType:0,iterations,memory:null,parallelism:null},masterKeyEncryptedUserKey:Key,masterKeyWrappedUserKey:Key,salt:email}
const Unlock={Kdf:{KdfType:0,Iterations:iterations,Memory:null,Parallelism:null},MasterKeyEncryptedUserKey:Key,MasterKeyWrappedUserKey:Key,Salt:email}
const profile={id:uid,name:'Me',email,emailVerified:true,premium:true,premiumFromOrganization:false,masterPasswordHint:null,culture:'en-US',twoFactorEnabled:TWO,key:Key,privateKey:PrivateKey,accountKeys:AccountKeys,securityStamp:'stamp',forcePasswordReset:false,usesKeyConnector:false,avatarColor:null,creationDate:now,organizations:[],providers:[],providerOrganizations:[],object:'profile'}
const jwt=()=>{const p=o=>Buffer.from(JSON.stringify(o)).toString('base64url');const t=Math.floor(Date.now()/1000);return `${p({alg:'RS256',typ:'JWT'})}.${p({nbf:t,exp:t+7200,iss:base()+'/identity',client_id:'cli',sub:uid,auth_time:t,premium:true,name:'Me',email,email_verified:true,sstamp:'stamp',device:'x',scope:['api','offline_access'],amr:['Application']})}.${p({x:1})}`}
const server=https.createServer({key:fs.readFileSync(dir+'/key.pem'),cert:fs.readFileSync(dir+'/cert.pem')},(q,r)=>{let body='';q.on('data',d=>body+=d);q.on('end',()=>{
 const path=q.url.split('?')[0]; const send=(o,s=200)=>{r.writeHead(s,{'content-type':'application/json'});r.end(o===null?'':JSON.stringify(o))}
 if(path.includes('prelogin'))return send({kdf:0,kdfIterations:iterations,kdfMemory:null,kdfParallelism:null,kdfSettings:unlock.kdf,salt:email})
 if(path==='/identity/connect/token'){const f=new URLSearchParams(body)
  const bad=m=>send({error:'invalid_grant',error_description:'invalid_username_or_password',ErrorModel:{Message:m,Object:'error'}},400)
  if(f.get('grant_type')==='password'&&f.get('password')!==hash)return bad('Username or password is incorrect. Try again.')
  if(f.get('grant_type')==='client_credentials'&&f.get('client_secret')!=='made-up-api-secret')return bad('client_id or client_secret is incorrect. Try again.')
  if(TWO&&f.get('grant_type')==='password'&&f.get('twoFactorToken')!=='123456'){if(f.get('twoFactorToken'))return bad('Two-step token is invalid. Try again.');return send({error:'invalid_grant',error_description:'Two factor required.',TwoFactorProviders:['0'],TwoFactorProviders2:{'0':null},MasterPasswordPolicy:null},400)}
  if(asks==='device'&&f.get('grant_type')==='password'&&f.get('newDeviceOtp')!=='654321')return send({error:'device_error',error_description:'New device verification required',DeviceVerified:false,ErrorModel:{Message:'new device verification required',Object:'error'}},400)
  return send({access_token:jwt(),expires_in:7200,token_type:'Bearer',refresh_token:'refresh',scope:'api offline_access',Key,PrivateKey,AccountKeys,Kdf:0,KdfIterations:iterations,KdfMemory:null,KdfParallelism:null,ResetMasterPassword:false,ForcePasswordReset:false,MasterPasswordPolicy:{Object:'masterPasswordPolicy'},UserDecryptionOptions:{HasMasterPassword:true,MasterPasswordUnlock:Unlock,Object:'userDecryptionOptions'}})}
 if(path==='/api/sync')return send({profile,folders:[{id:folder,name:e('Work'),revisionDate:now,object:'folder'}],collections:[],ciphers,domains:{equivalentDomains:[],globalEquivalentDomains:[],object:'domains'},policies:[],sends:[],userDecryption:{masterPasswordUnlock:unlock},object:'sync'})
 const gone=path.match(/^\/api\/ciphers\/([0-9a-f-]+)\/delete$/)
 if(gone&&q.method==='PUT'){const item=ciphers.find(item=>item.id===gone[1]);if(item)item.deletedDate=new Date().toISOString();return send({})}
 const write=path.match(/^\/api\/ciphers(?:\/([0-9a-f-]+))?$/)
 if(write&&(q.method==='POST'||q.method==='PUT')){const given=JSON.parse(body), made=new Date().toISOString()
  const fields={...given}; for(const key of ['encryptedFor','attachments','lastKnownRevisionDate','collectionIds'])delete fields[key]
  const at=ciphers.findIndex(item=>item.id===write[1]), old=ciphers[at]
  const item={...cipher(),...old,...fields,id:old?.id??c.randomUUID(),revisionDate:made,creationDate:old?.creationDate??made}
  if(old)ciphers[at]=item;else ciphers.push(item)
  fs.appendFileSync(dir+'/requests',body+'\n')
  return send(item)}
 if(path==='/api/accounts/profile')return send(profile)
 if(path==='/api/accounts/revision-date')return send(Date.now())
 if(path==='/api/config')return send({version:'2026.10.0',gitHash:'x',server:null,environment:{cloudRegion:'self-hosted',vault:base()+'',api:base()+'/api',identity:base()+'/identity',notifications:null,sso:''},featureStates:{},object:'config'})
 send({},path.includes('/identity')?404:200)
})}).listen(0,'127.0.0.1',function(){console.log(this.address().port)})
