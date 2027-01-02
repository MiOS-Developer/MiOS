// AI-hint: Fetches one web page and prints its readable text, links and stated article dates as JSON; publication, modification, retrieval and event dates stay distinct.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/web_research.py, usr/libexec/mios/mios-crawl, usr/libexec/mios/mios-firecrawl
use crate::{
    shared::mios_public_web::{self, Web, WEB},
    support::{Json, Outcome},
};
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader, Read},
    os::fd::AsRawFd,
    process::{ChildStdout, Stdio},
    sync::OnceLock,
};

pub const TOOLS: &[crate::Tool] = &[("mios-web-extract", main)];

const USAGE: &str = "usage: mios-web-extract [-h] [-n LIMIT] [--timeout TIMEOUT] [--json] url";
const AGENT: &str = "User-Agent: mios-web-extract/1 (+local MiOS)";
const BODY_MAX: u64 = 3_000_000;
const REDIRECTS: usize = 10;
const DROPPED: &[&str] = &[
    "script", "style", "head", "nav", "footer", "aside", "svg", "noscript", "form", "button",
    "select", "dialog", "iframe", "template",
];
/// Elements whose content holds no tags.
const RAW: &[&str] = &[
    "script", "style", "xmp", "iframe", "noembed", "noframes", "textarea", "title",
];
const ARTICLE_TYPES: &[&str] = &["Article", "NewsArticle", "BlogPosting", "Report"];

/// Every HTML character reference in code order: `@hex` sets the next code (`@hex+hex` a pair), `~name` is
/// another name for the last one, and a trailing `.` marks a name that needs no semicolon.
const ENTITIES: &str = "\
    @9 Tab NewLine @21 excl QUOT. ~quot. num dollar percnt AMP. ~amp. apos lpar rpar ast ~midast \
    plus comma @2e period sol @3a colon semi LT. ~lt. @3c+20d2 nvlt @3d equals @3d+20e5 bne @3e \
    GT. ~gt. @3e+20d2 nvgt @3f quest commat @5b lbrack ~lsqb bsol rbrack ~rsqb Hat UnderBar \
    ~lowbar DiacriticalGrave ~grave @66+6a fjlig @7b lbrace ~lcub VerticalLine ~verbar ~vert \
    rbrace ~rcub @a0 NonBreakingSpace ~nbsp. iexcl. cent. pound. curren. yen. brvbar. sect. Dot \
    ~DoubleDot ~die ~uml. COPY. ~copy. ordf. laquo. not. shy. REG. ~circledR ~reg. macr. ~strns \
    deg. PlusMinus ~plusmn. ~pm sup2. sup3. DiacriticalAcute ~acute. micro. para. CenterDot \
    ~centerdot ~middot. Cedilla ~cedil. sup1. ordm. raquo. frac14. frac12. ~half frac34. iquest. \
    Agrave. Aacute. Acirc. Atilde. Auml. Aring. ~angst AElig. Ccedil. Egrave. Eacute. Ecirc. Euml. \
    Igrave. Iacute. Icirc. Iuml. ETH. Ntilde. Ograve. Oacute. Ocirc. Otilde. Ouml. times. Oslash. \
    Ugrave. Uacute. Ucirc. Uuml. Yacute. THORN. szlig. agrave. aacute. acirc. atilde. auml. aring. \
    aelig. ccedil. egrave. eacute. ecirc. euml. igrave. iacute. icirc. iuml. eth. ntilde. ograve. \
    oacute. ocirc. otilde. ouml. div ~divide. oslash. ugrave. uacute. ucirc. uuml. yacute. thorn. \
    yuml. Amacr amacr Abreve abreve Aogon aogon Cacute cacute Ccirc ccirc Cdot cdot Ccaron ccaron \
    Dcaron dcaron Dstrok dstrok Emacr emacr @116 Edot edot Eogon eogon Ecaron ecaron Gcirc gcirc \
    Gbreve gbreve Gdot gdot Gcedil @124 Hcirc hcirc Hstrok hstrok Itilde itilde Imacr imacr @12e \
    Iogon iogon Idot imath ~inodot IJlig ijlig Jcirc jcirc Kcedil kcedil kgreen Lacute lacute \
    Lcedil lcedil Lcaron lcaron Lmidot lmidot Lstrok lstrok Nacute nacute Ncedil ncedil Ncaron \
    ncaron napos ENG eng Omacr omacr @150 Odblac odblac OElig oelig Racute racute Rcedil rcedil \
    Rcaron rcaron Sacute sacute Scirc scirc Scedil scedil Scaron scaron Tcedil tcedil Tcaron \
    tcaron Tstrok tstrok Utilde utilde Umacr umacr Ubreve ubreve Uring uring Udblac udblac Uogon \
    uogon Wcirc wcirc Ycirc ycirc Yuml Zacute zacute Zdot zdot Zcaron zcaron @192 fnof @1b5 imped \
    @1f5 gacute @237 jmath @2c6 circ Hacek ~caron @2d8 Breve ~breve DiacriticalDot ~dot ring ogon \
    DiacriticalTilde ~tilde DiacriticalDoubleAcute ~dblac @311 DownBreve @391 Alpha Beta Gamma \
    Delta Epsilon Zeta Eta Theta Iota Kappa Lambda Mu Nu Xi Omicron Pi Rho @3a3 Sigma Tau Upsilon \
    Phi Chi Psi Omega ~ohm @3b1 alpha beta gamma delta epsi ~epsilon zeta eta theta iota kappa \
    lambda mu nu xi omicron pi rho sigmaf ~sigmav ~varsigma sigma tau upsi ~upsilon phi chi psi \
    omega @3d1 thetasym ~thetav ~vartheta Upsi ~upsih @3d5 phiv ~straightphi ~varphi piv ~varpi \
    @3dc Gammad digamma ~gammad @3f0 kappav ~varkappa rhov ~varrho @3f5 epsiv ~straightepsilon \
    ~varepsilon backepsilon ~bepsi @401 IOcy DJcy GJcy Jukcy DScy Iukcy YIcy Jsercy LJcy NJcy \
    TSHcy KJcy @40e Ubrcy DZcy Acy Bcy Vcy Gcy Dcy IEcy ZHcy Zcy Icy Jcy Kcy Lcy Mcy Ncy Ocy Pcy \
    Rcy Scy Tcy Ucy Fcy KHcy TScy CHcy SHcy SHCHcy HARDcy Ycy SOFTcy Ecy YUcy YAcy acy bcy vcy gcy \
    dcy iecy zhcy zcy icy jcy kcy lcy mcy ncy ocy pcy rcy scy tcy ucy fcy khcy tscy chcy shcy \
    shchcy hardcy ycy softcy ecy yucy yacy @451 iocy djcy gjcy jukcy dscy iukcy yicy jsercy ljcy \
    njcy tshcy kjcy @45e ubrcy dzcy @2002 ensp emsp emsp13 emsp14 @2007 numsp puncsp ThinSpace \
    ~thinsp VeryThinSpace ~hairsp NegativeMediumSpace ~NegativeThickSpace ~NegativeThinSpace \
    ~NegativeVeryThinSpace ~ZeroWidthSpace zwnj zwj lrm rlm dash ~hyphen @2013 ndash mdash horbar \
    Verbar ~Vert @2018 OpenCurlyQuote ~lsquo CloseCurlyQuote ~rsquo ~rsquor lsquor ~sbquo @201c \
    OpenCurlyDoubleQuote ~ldquo CloseCurlyDoubleQuote ~rdquo ~rdquor bdquo ~ldquor @2020 dagger \
    Dagger ~ddagger bull ~bullet @2025 nldr hellip ~mldr @2030 permil pertenk prime Prime tprime \
    backprime ~bprime @2039 lsaquo rsaquo @203e OverBar ~oline @2041 caret @2043 hybull frasl \
    @204f bsemi @2057 qprime @205f MediumSpace @205f+200a ThickSpace @2060 NoBreak ApplyFunction \
    ~af InvisibleTimes ~it InvisibleComma ~ic @20ac euro @20db TripleDot ~tdot DotDot @2102 Copf \
    ~complexes @2105 incare @210a gscr HilbertSpace ~Hscr ~hamilt Hfr ~Poincareplane Hopf \
    ~quaternions planckh hbar ~hslash ~planck ~plankv Iscr ~imagline Ifr ~Im ~image ~imagpart \
    Laplacetrf ~Lscr ~lagran ell @2115 Nopf ~naturals numero copysr weierp ~wp Popf ~primes Qopf \
    ~rationals Rscr ~realine Re ~Rfr ~real ~realpart Ropf ~reals rx @2122 TRADE ~trade @2124 Zopf \
    ~integers @2127 mho Zfr ~zeetrf iiota @212c Bernoullis ~Bscr ~bernou Cayleys ~Cfr @212f escr \
    Escr ~expectation Fouriertrf ~Fscr @2133 Mellintrf ~Mscr ~phmmat order ~orderof ~oscr alefsym \
    ~aleph beth gimel daleth @2145 CapitalDifferentialD ~DD DifferentialD ~dd ExponentialE ~ee \
    ~exponentiale ImaginaryI ~ii @2153 frac13 frac23 frac15 frac25 frac35 frac45 frac16 frac56 \
    frac18 frac38 frac58 frac78 @2190 LeftArrow ~ShortLeftArrow ~larr ~leftarrow ~slarr \
    ShortUpArrow ~UpArrow ~uarr ~uparrow RightArrow ~ShortRightArrow ~rarr ~rightarrow ~srarr \
    DownArrow ~ShortDownArrow ~darr ~downarrow LeftRightArrow ~harr ~leftrightarrow UpDownArrow \
    ~updownarrow ~varr UpperLeftArrow ~nwarr ~nwarrow UpperRightArrow ~nearr ~nearrow \
    LowerRightArrow ~searr ~searrow LowerLeftArrow ~swarr ~swarrow nlarr ~nleftarrow nrarr \
    ~nrightarrow @219d rarrw ~rightsquigarrow @219d+338 nrarrw @219e Larr ~twoheadleftarrow Uarr \
    Rarr ~twoheadrightarrow Darr larrtl ~leftarrowtail rarrtl ~rightarrowtail LeftTeeArrow \
    ~mapstoleft UpTeeArrow ~mapstoup RightTeeArrow ~map ~mapsto DownTeeArrow ~mapstodown @21a9 \
    hookleftarrow ~larrhk hookrightarrow ~rarrhk larrlp ~looparrowleft looparrowright ~rarrlp \
    harrw ~leftrightsquigarrow nharr ~nleftrightarrow @21b0 Lsh ~lsh Rsh ~rsh ldsh rdsh @21b5 \
    crarr cularr ~curvearrowleft curarr ~curvearrowright @21ba circlearrowleft ~olarr \
    circlearrowright ~orarr LeftVector ~leftharpoonup ~lharu DownLeftVector ~leftharpoondown \
    ~lhard RightUpVector ~uharr ~upharpoonright LeftUpVector ~uharl ~upharpoonleft RightVector \
    ~rharu ~rightharpoonup DownRightVector ~rhard ~rightharpoondown RightDownVector ~dharr \
    ~downharpoonright LeftDownVector ~dharl ~downharpoonleft RightArrowLeftArrow ~rightleftarrows \
    ~rlarr UpArrowDownArrow ~udarr LeftArrowRightArrow ~leftrightarrows ~lrarr leftleftarrows \
    ~llarr upuparrows ~uuarr rightrightarrows ~rrarr ddarr ~downdownarrows ReverseEquilibrium \
    ~leftrightharpoons ~lrhar Equilibrium ~rightleftharpoons ~rlhar nLeftarrow ~nlArr \
    nLeftrightarrow ~nhArr nRightarrow ~nrArr DoubleLeftArrow ~Leftarrow ~lArr DoubleUpArrow \
    ~Uparrow ~uArr DoubleRightArrow ~Implies ~Rightarrow ~rArr DoubleDownArrow ~Downarrow ~dArr \
    DoubleLeftRightArrow ~Leftrightarrow ~hArr ~iff DoubleUpDownArrow ~Updownarrow ~vArr nwArr \
    neArr seArr swArr Lleftarrow ~lAarr Rrightarrow ~rAarr @21dd zigrarr @21e4 LeftArrowBar ~larrb \
    RightArrowBar ~rarrb @21f5 DownArrowUpArrow ~duarr @21fd loarr roarr hoarr ForAll ~forall comp \
    ~complement PartialD ~part @2202+338 npart @2203 Exists ~exist NotExists ~nexist ~nexists \
    empty ~emptyset ~emptyv ~varnothing @2207 Del ~nabla Element ~in ~isin ~isinv NotElement \
    ~notin ~notinva @220b ReverseElement ~SuchThat ~ni ~niv NotReverseElement ~notni ~notniva \
    @220f Product ~prod Coproduct ~coprod Sum ~sum minus MinusPlus ~mnplus ~mp dotplus ~plusdo \
    @2216 Backslash ~setminus ~setmn ~smallsetminus ~ssetmn lowast SmallCircle ~compfn @221a Sqrt \
    ~radic @221d Proportional ~prop ~propto ~varpropto ~vprop infin angrt ang ~angle @2220+20d2 \
    nang @2221 angmsd ~measuredangle angsph VerticalBar ~mid ~shortmid ~smid NotVerticalBar ~nmid \
    ~nshortmid ~nsmid DoubleVerticalBar ~par ~parallel ~shortparallel ~spar NotDoubleVerticalBar \
    ~npar ~nparallel ~nshortparallel ~nspar and ~wedge or ~vee cap @2229+fe00 caps @222a cup \
    @222a+fe00 cups @222b Integral ~int Int iiint ~tint ContourIntegral ~conint ~oint Conint \
    ~DoubleContourIntegral Cconint cwint ClockwiseContourIntegral ~cwconint \
    CounterClockwiseContourIntegral ~awconint Therefore ~there4 ~therefore Because ~becaus \
    ~because ratio Colon ~Proportion dotminus ~minusd @223a mDDot homtht Tilde ~sim ~thicksim \
    ~thksim @223c+20d2 nvsim @223d backsim ~bsim @223d+331 race @223e ac ~mstpos @223e+333 acE \
    @223f acd VerticalTilde ~wr ~wreath NotTilde ~nsim EqualTilde ~eqsim ~esim @2242+338 \
    NotEqualTilde ~nesim @2243 TildeEqual ~sime ~simeq NotTildeEqual ~nsime ~nsimeq TildeFullEqual \
    ~cong simne NotTildeFullEqual ~ncong TildeTilde ~ap ~approx ~asymp ~thickapprox ~thkap \
    NotTildeTilde ~nap ~napprox ape ~approxeq apid @224b+338 napid @224c backcong ~bcong CupCap \
    ~asympeq @224d+20d2 nvap @224e Bumpeq ~HumpDownHump ~bump @224e+338 NotHumpDownHump ~nbump \
    @224f HumpEqual ~bumpe ~bumpeq @224f+338 NotHumpEqual ~nbumpe @2250 DotEqual ~doteq ~esdot \
    @2250+338 nedot @2251 doteqdot ~eDot efDot ~fallingdotseq erDot ~risingdotseq Assign ~colone \
    ~coloneq ecolon ~eqcolon ecir ~eqcirc circeq ~cire @2259 wedgeq veeeq @225c triangleq ~trie \
    @225f equest ~questeq NotEqual ~ne Congruent ~equiv @2261+20e5 bnequiv @2262 NotCongruent \
    ~nequiv @2264 le ~leq @2264+20d2 nvle @2265 GreaterEqual ~ge ~geq @2265+20d2 nvge @2266 \
    LessFullEqual ~lE ~leqq @2266+338 nlE ~nleqq @2267 GreaterFullEqual ~gE ~geqq @2267+338 \
    NotGreaterFullEqual ~ngE ~ngeqq @2268 lnE ~lneqq @2268+fe00 lvertneqq ~lvnE @2269 gnE ~gneqq \
    @2269+fe00 gvertneqq ~gvnE @226a Lt ~NestedLessLess ~ll @226a+338 NotLessLess ~nLtv @226a+20d2 \
    nLt @226b Gt ~NestedGreaterGreater ~gg @226b+338 NotGreaterGreater ~nGtv @226b+20d2 nGt @226c \
    between ~twixt NotCupCap NotLess ~nless ~nlt NotGreater ~ngt ~ngtr NotLessEqual ~nle ~nleq \
    NotGreaterEqual ~nge ~ngeq LessTilde ~lesssim ~lsim GreaterTilde ~gsim ~gtrsim NotLessTilde \
    ~nlsim NotGreaterTilde ~ngsim LessGreater ~lessgtr ~lg GreaterLess ~gl ~gtrless NotLessGreater \
    ~ntlg NotGreaterLess ~ntgl Precedes ~pr ~prec Succeeds ~sc ~succ PrecedesSlantEqual ~prcue \
    ~preccurlyeq SucceedsSlantEqual ~sccue ~succcurlyeq PrecedesTilde ~precsim ~prsim \
    SucceedsTilde ~scsim ~succsim @227f+338 NotSucceedsTilde @2280 NotPrecedes ~npr ~nprec \
    NotSucceeds ~nsc ~nsucc sub ~subset @2282+20d2 NotSubset ~nsubset ~vnsub @2283 Superset ~sup \
    ~supset @2283+20d2 NotSuperset ~nsupset ~vnsup @2284 nsub nsup SubsetEqual ~sube ~subseteq \
    SupersetEqual ~supe ~supseteq NotSubsetEqual ~nsube ~nsubseteq NotSupersetEqual ~nsupe \
    ~nsupseteq subne ~subsetneq @228a+fe00 varsubsetneq ~vsubne @228b supne ~supsetneq @228b+fe00 \
    varsupsetneq ~vsupne @228d cupdot UnionPlus ~uplus SquareSubset ~sqsub ~sqsubset @228f+338 \
    NotSquareSubset @2290 SquareSuperset ~sqsup ~sqsupset @2290+338 NotSquareSuperset @2291 \
    SquareSubsetEqual ~sqsube ~sqsubseteq SquareSupersetEqual ~sqsupe ~sqsupseteq \
    SquareIntersection ~sqcap @2293+fe00 sqcaps @2294 SquareUnion ~sqcup @2294+fe00 sqcups @2295 \
    CirclePlus ~oplus CircleMinus ~ominus CircleTimes ~otimes osol CircleDot ~odot circledcirc \
    ~ocir circledast ~oast @229d circleddash ~odash boxplus ~plusb boxminus ~minusb boxtimes \
    ~timesb dotsquare ~sdotb RightTee ~vdash LeftTee ~dashv DownTee ~top UpTee ~bot ~bottom ~perp \
    @22a7 models DoubleRightTee ~vDash Vdash Vvdash VDash nvdash nvDash nVdash nVDash prurel @22b2 \
    LeftTriangle ~vartriangleleft ~vltri RightTriangle ~vartriangleright ~vrtri LeftTriangleEqual \
    ~ltrie ~trianglelefteq @22b4+20d2 nvltrie @22b5 RightTriangleEqual ~rtrie ~trianglerighteq \
    @22b5+20d2 nvrtrie @22b6 origof imof multimap ~mumap hercon intcal ~intercal veebar @22bd \
    barvee angrtvb lrtri Wedge ~bigwedge ~xwedge Vee ~bigvee ~xvee Intersection ~bigcap ~xcap \
    Union ~bigcup ~xcup Diamond ~diam ~diamond sdot Star ~sstarf divideontimes ~divonx bowtie \
    ltimes rtimes leftthreetimes ~lthree rightthreetimes ~rthree backsimeq ~bsime curlyvee ~cuvee \
    curlywedge ~cuwed Sub ~Subset Sup ~Supset Cap Cup fork ~pitchfork epar lessdot ~ltdot gtdot \
    ~gtrdot Ll @22d8+338 nLl @22d9 Gg ~ggg @22d9+338 nGg @22da LessEqualGreater ~leg ~lesseqgtr \
    @22da+fe00 lesg @22db GreaterEqualLess ~gel ~gtreqless @22db+fe00 gesl @22de cuepr \
    ~curlyeqprec cuesc ~curlyeqsucc NotPrecedesSlantEqual ~nprcue NotSucceedsSlantEqual ~nsccue \
    NotSquareSubsetEqual ~nsqsube NotSquareSupersetEqual ~nsqsupe @22e6 lnsim gnsim precnsim \
    ~prnsim scnsim ~succnsim NotLeftTriangle ~nltri ~ntriangleleft NotRightTriangle ~nrtri \
    ~ntriangleright NotLeftTriangleEqual ~nltrie ~ntrianglelefteq NotRightTriangleEqual ~nrtrie \
    ~ntrianglerighteq vellip ctdot utdot dtdot disin isinsv isins isindot @22f5+338 notindot @22f6 \
    notinvc notinvb @22f9 isinE @22f9+338 notinE @22fa nisd xnis nis notnivc notnivb @2305 barwed \
    ~barwedge Barwed ~doublebarwedge @2308 LeftCeiling ~lceil RightCeiling ~rceil LeftFloor \
    ~lfloor RightFloor ~rfloor drcrop dlcrop urcrop ulcrop bnot @2312 profline profsurf @2315 \
    telrec target @231c ulcorn ~ulcorner urcorn ~urcorner dlcorn ~llcorner drcorn ~lrcorner @2322 \
    frown ~sfrown smile ~ssmile @232d cylcty profalar @2336 topbot @233d ovbar @233f solbar @237c \
    angzarr @23b0 lmoust ~lmoustache rmoust ~rmoustache @23b4 OverBracket ~tbrk UnderBracket ~bbrk \
    bbrktbrk @23dc OverParenthesis UnderParenthesis OverBrace UnderBrace @23e2 trpezium @23e7 \
    elinters @2423 blank @24c8 circledS ~oS @2500 HorizontalLine ~boxh @2502 boxv @250c boxdr \
    @2510 boxdl @2514 boxur @2518 boxul @251c boxvr @2524 boxvl @252c boxhd @2534 boxhu @253c \
    boxvh @2550 boxH boxV boxdR boxDr boxDR boxdL boxDl boxDL boxuR boxUr boxUR boxuL boxUl boxUL \
    boxvR boxVr boxVR boxvL boxVl boxVL boxHd boxhD boxHD boxHu boxhU boxHU boxvH boxVh boxVH \
    @2580 uhblk @2584 lhblk @2588 block @2591 blk14 blk12 blk34 @25a1 Square ~squ ~square @25aa \
    FilledVerySmallSquare ~blacksquare ~squarf ~squf EmptyVerySmallSquare @25ad rect marker @25b1 \
    fltns @25b3 bigtriangleup ~xutri blacktriangle ~utrif triangle ~utri @25b8 blacktriangleright \
    ~rtrif rtri ~triangleright @25bd bigtriangledown ~xdtri blacktriangledown ~dtrif dtri \
    ~triangledown @25c2 blacktriangleleft ~ltrif ltri ~triangleleft @25ca loz ~lozenge cir @25ec \
    tridot @25ef bigcirc ~xcirc @25f8 ultri urtri lltri EmptySmallSquare FilledSmallSquare @2605 \
    bigstar ~starf star @260e phone @2640 female @2642 male @2660 spades ~spadesuit @2663 clubs \
    ~clubsuit @2665 hearts ~heartsuit diamondsuit ~diams @266a sung @266d flat natur ~natural \
    sharp @2713 check ~checkmark @2717 cross @2720 malt ~maltese @2736 sext @2758 \
    VerticalSeparator @2772 lbbrk rbbrk @27c8 bsolhsub suphsol @27e6 LeftDoubleBracket ~lobrk \
    RightDoubleBracket ~robrk LeftAngleBracket ~lang ~langle RightAngleBracket ~rang ~rangle Lang \
    Rang loang roang @27f5 LongLeftArrow ~longleftarrow ~xlarr LongRightArrow ~longrightarrow \
    ~xrarr LongLeftRightArrow ~longleftrightarrow ~xharr DoubleLongLeftArrow ~Longleftarrow ~xlArr \
    DoubleLongRightArrow ~Longrightarrow ~xrArr DoubleLongLeftRightArrow ~Longleftrightarrow \
    ~xhArr @27fc longmapsto ~xmap @27ff dzigrarr @2902 nvlArr nvrArr nvHarr Map @290c lbarr bkarow \
    ~rbarr lBarr dbkarow ~rBarr RBarr ~drbkarow DDotrahd UpArrowBar DownArrowBar @2916 Rarrtl \
    @2919 latail ratail lAtail rAtail larrfs rarrfs larrbfs rarrbfs @2923 nwarhk nearhk hksearow \
    ~searhk hkswarow ~swarhk nwnear nesear ~toea seswar ~tosa swnwar @2933 rarrc @2933+338 nrarrc \
    @2935 cudarrr ldca rdca cudarrl larrpl @293c curarrm cularrp @2945 rarrpl @2948 harrcir \
    Uarrocir lurdshar ldrushar @294e LeftRightVector RightUpDownVector DownLeftRightVector \
    LeftUpDownVector LeftVectorBar RightVectorBar RightUpVectorBar RightDownVectorBar \
    DownLeftVectorBar DownRightVectorBar LeftUpVectorBar LeftDownVectorBar LeftTeeVector \
    RightTeeVector RightUpTeeVector RightDownTeeVector DownLeftTeeVector DownRightTeeVector \
    LeftUpTeeVector LeftDownTeeVector lHar uHar rHar dHar luruhar ldrdhar ruluhar rdldhar lharul \
    llhard rharul lrhard UpEquilibrium ~udhar ReverseUpEquilibrium ~duhar RoundImplies erarr \
    simrarr larrsim rarrsim rarrap ltlarr @2978 gtrarr subrarr @297b suplarr lfisht rfisht ufisht \
    dfisht @2985 lopar ropar @298b lbrke rbrke lbrkslu rbrksld lbrksld rbrkslu langd rangd lparlt \
    rpargt gtlPar ltrPar @299a vzigzag @299c vangrt angrtvbd @29a4 ange range dwangle uwangle \
    angmsdaa angmsdab angmsdac angmsdad angmsdae angmsdaf angmsdag angmsdah bemptyv demptyv \
    cemptyv raemptyv laemptyv ohbar omid opar @29b9 operp @29bb olcross odsold @29be olcir ofcir \
    olt ogt cirscir cirE solb bsolb @29c9 boxbox @29cd trisb rtriltri LeftTriangleBar @29cf+338 \
    NotLeftTriangleBar @29d0 RightTriangleBar @29d0+338 NotRightTriangleBar @29dc iinfin infintie \
    nvinfin @29e3 eparsl smeparsl eqvparsl @29eb blacklozenge ~lozf @29f4 RuleDelayed @29f6 dsol \
    @2a00 bigodot ~xodot bigoplus ~xoplus bigotimes ~xotime @2a04 biguplus ~xuplus @2a06 bigsqcup \
    ~xsqcup @2a0c iiiint ~qint fpartint @2a10 cirfnint awint rppolint scpolint npolint pointint \
    quatint intlarhk @2a22 pluscir plusacir simplus plusdu plussim plustwo @2a29 mcomma minusdu \
    @2a2d loplus roplus Cross timesd timesbar @2a33 smashp lotimes rotimes otimesas Otimes odiv \
    triplus triminus tritime intprod ~iprod @2a3f amalg capdot @2a42 ncup ncap capand cupor cupcap \
    capcup cupbrcap capbrcup cupcup capcap ccups ccaps @2a50 ccupssm @2a53 And Or andand oror \
    orslope andslope @2a5a andv orv andd ord @2a5f wedbar @2a66 sdote @2a6a simdot @2a6d congdot \
    @2a6d+338 ncongdot @2a6e easter apacir apE @2a70+338 napE @2a71 eplus pluse Esim Colone Equal \
    @2a77 ddotseq ~eDDot equivDD ltcir gtcir ltquest gtquest LessSlantEqual ~leqslant ~les \
    @2a7d+338 NotLessSlantEqual ~nleqslant ~nles @2a7e GreaterSlantEqual ~geqslant ~ges @2a7e+338 \
    NotGreaterSlantEqual ~ngeqslant ~nges @2a7f lesdot gesdot lesdoto gesdoto lesdotor gesdotol \
    lap ~lessapprox gap ~gtrapprox lne ~lneq gne ~gneq lnap ~lnapprox gnap ~gnapprox lEg \
    ~lesseqqgtr gEl ~gtreqqless lsime gsime lsimg gsiml lgE glE lesges gesles els ~eqslantless egs \
    ~eqslantgtr elsdot egsdot el eg @2a9d siml simg simlE simgE LessLess @2aa1+338 \
    NotNestedLessLess @2aa2 GreaterGreater @2aa2+338 NotNestedGreaterGreater @2aa4 glj gla ltcc \
    gtcc lescc gescc smt lat smte @2aac+fe00 smtes @2aad late @2aad+fe00 lates @2aae bumpE \
    PrecedesEqual ~pre ~preceq @2aaf+338 NotPrecedesEqual ~npre ~npreceq @2ab0 SucceedsEqual ~sce \
    ~succeq @2ab0+338 NotSucceedsEqual ~nsce ~nsucceq @2ab3 prE scE precneqq ~prnE scnE ~succneqq \
    prap ~precapprox scap ~succapprox precnapprox ~prnap scnap ~succnapprox Pr Sc subdot supdot \
    subplus supplus submult supmult subedot supedot subE ~subseteqq @2ac5+338 nsubE ~nsubseteqq \
    @2ac6 supE ~supseteqq @2ac6+338 nsupE ~nsupseteqq @2ac7 subsim supsim @2acb subnE ~subsetneqq \
    @2acb+fe00 varsubsetneqq ~vsubnE @2acc supnE ~supsetneqq @2acc+fe00 varsupsetneqq ~vsupnE \
    @2acf csub csup csube csupe subsup supsub subsub supsup suphsub supdsub forkv topfork mlcp \
    @2ae4 Dashv ~DoubleLeftTee @2ae6 Vdashl Barv vBar vBarv @2aeb Vbar Not bNot rnmid cirmid \
    midcir topcir nhpar parsim @2afd parsl @2afd+20e5 nparsl @fb00 fflig filig fllig ffilig ffllig \
    @1d49c Ascr @1d49e Cscr Dscr @1d4a2 Gscr @1d4a5 Jscr Kscr @1d4a9 Nscr Oscr Pscr Qscr @1d4ae \
    Sscr Tscr Uscr Vscr Wscr Xscr Yscr Zscr ascr bscr cscr dscr @1d4bb fscr @1d4bd hscr iscr jscr \
    kscr lscr mscr nscr @1d4c5 pscr qscr rscr sscr tscr uscr vscr wscr xscr yscr zscr @1d504 Afr \
    Bfr @1d507 Dfr Efr Ffr Gfr @1d50d Jfr Kfr Lfr Mfr Nfr Ofr Pfr Qfr @1d516 Sfr Tfr Ufr Vfr Wfr \
    Xfr Yfr @1d51e afr bfr cfr dfr efr ffr gfr hfr ifr jfr kfr lfr mfr nfr ofr pfr qfr rfr sfr tfr \
    ufr vfr wfr xfr yfr zfr Aopf Bopf @1d53b Dopf Eopf Fopf Gopf @1d540 Iopf Jopf Kopf Lopf Mopf \
    @1d546 Oopf @1d54a Sopf Topf Uopf Vopf Wopf Xopf Yopf @1d552 aopf bopf copf dopf eopf fopf \
    gopf hopf iopf jopf kopf lopf mopf nopf oopf popf qopf ropf sopf topf uopf vopf wopf xopf yopf \
    zopf";
/// What the numeric references 0x80..=0x9f mean.
const WINDOWS_1252: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";

/// The text a name stands for, and whether it needs no semicolon.
fn entity(name: &str) -> Option<&'static (String, bool)> {
    static NAMES: OnceLock<HashMap<&str, (String, bool)>> = OnceLock::new();
    let names = NAMES.get_or_init(|| {
        let (mut next, mut fresh, mut value, mut names) = (0, false, String::new(), HashMap::new());
        for word in ENTITIES.split_whitespace() {
            if let Some(codes) = word.strip_prefix('@') {
                let codes = codes.split('+').map(|c| u32::from_str_radix(c, 16));
                let codes: Vec<_> = codes.map(Result::unwrap_or_default).collect();
                next = codes[0];
                value = codes.into_iter().filter_map(char::from_u32).collect();
                fresh = true;
                continue;
            }
            let (alias, bare) = (word.strip_prefix('~'), word.ends_with('.'));
            if alias.is_none() {
                if !fresh {
                    value = char::from_u32(next).into_iter().collect();
                }
                next += 1;
                fresh = false;
            }
            let name = alias.unwrap_or(word).trim_end_matches('.');
            names.insert(name, (value.clone(), bare));
        }
        names
    });
    names.get(name)
}

/// The names HTML accepts without a semicolon.
fn bare_entity(name: &str) -> Option<&'static str> {
    entity(name)
        .filter(|found| found.1)
        .map(|found| found.0.as_str())
}

fn numeric(digits: &str, radix: u32) -> Option<char> {
    let code = u32::from_str_radix(digits, radix).unwrap_or(u32::MAX);
    match code {
        0 => Some('\u{fffd}'),
        0x80..=0x9f => WINDOWS_1252.chars().nth(code as usize - 0x80),
        1..=8 | 0xb | 0xe..=0x1f | 0x7f | 0xfdd0..=0xfdef => None,
        _ if code & 0xfffe == 0xfffe && code <= 0x10ffff => None,
        _ => Some(char::from_u32(code).unwrap_or('\u{fffd}')),
    }
}

/// `html.unescape`; an attribute value decodes a bare name only when it is the whole word and no `=` follows.
fn unescape(text: &str, attribute: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        if let Some(number) = rest.strip_prefix('#') {
            let (radix, digits) = match number.strip_prefix(['x', 'X']) {
                Some(hex) => (16, hex),
                None => (10, number),
            };
            let end = digits
                .find(|c: char| !c.is_digit(radix))
                .unwrap_or(digits.len());
            if end > 0 {
                out.extend(numeric(&digits[..end], radix));
                rest = digits[end..].strip_prefix(';').unwrap_or(&digits[end..]);
                continue;
            }
        }
        let end = rest
            .char_indices()
            .take_while(|(at, c)| match attribute {
                true => c.is_ascii_alphabetic() || (*at > 0 && c.is_ascii_digit()),
                false => !"\t\n\x0c <&#;".contains(*c),
            })
            .take(if attribute { usize::MAX } else { 32 })
            .last()
            .map_or(0, |(at, c)| at + c.len_utf8());
        let (name, after) = rest.split_at(end);
        let found = if let Some(c) = entity(name).filter(|_| after.starts_with(';')) {
            Some((c.0.as_str(), end + 1))
        } else if attribute {
            bare_entity(name)
                .filter(|_| !after.starts_with(['=', ';']))
                .map(|c| (c, end))
        } else {
            (2..=end)
                .rev()
                .find_map(|cut| Some((bare_entity(name.get(..cut)?)?, cut)))
        };
        match found {
            Some((c, used)) => {
                out.push_str(c);
                rest = &rest[used..];
            }
            None => out.push('&'),
        }
    }
    out + rest
}

fn space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

fn next(html: &str, from: usize, what: &str) -> Option<usize> {
    html.get(from..)?.find(what).map(|at| from + at)
}

/// Where `</name` followed by one of `after` starts.
fn closer(html: &str, mut from: usize, name: &str, after: &[u8]) -> Option<usize> {
    let bytes = html.as_bytes();
    while let Some(at) = next(html, from, "</") {
        let end = at + 2 + name.len();
        if bytes.get(end).is_some_and(|b| after.contains(b))
            && bytes[at + 2..end].eq_ignore_ascii_case(name.as_bytes())
        {
            return Some(at);
        }
        from = at + 2;
    }
    None
}

/// Each `<name …>…</name>` up to the first closing tag, as (start, content start, content end, end).
fn elements(html: &str, names: &[&'static str]) -> Vec<(usize, usize, usize, usize)> {
    let (mut found, mut unclosed, mut from) = (Vec::new(), HashSet::new(), 0);
    while let Some(start) = next(html, from, "<") {
        from = start + 1;
        let opens = |name: &&&str| {
            let end = from + name.len();
            html.get(from..end)
                .is_some_and(|tag| tag.eq_ignore_ascii_case(name))
                && !html[end..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
        };
        let Some(name) = names.iter().find(opens).filter(|n| !unclosed.contains(*n)) else {
            continue;
        };
        let Some(content) = next(html, from, ">").map(|at| at + 1) else {
            break;
        };
        if let Some(close) = closer(html, content, name, b">") {
            from = close + name.len() + 3;
            found.push((start, content, close, from));
        } else {
            unclosed.insert(name);
        }
    }
    found
}

fn contents<'a>(html: &'a str, names: &[&'static str]) -> Vec<&'a str> {
    let found = elements(html, names).into_iter();
    found.map(|(_, from, to, _)| &html[from..to]).collect()
}

fn without_dropped(html: &str) -> String {
    let (mut out, mut from) = (String::with_capacity(html.len()), 0);
    for (start, _, _, end) in elements(html, DROPPED) {
        out.push_str(&html[from..start]);
        out.push(' ');
        from = end;
    }
    out + &html[from..]
}

fn readable(html: &str) -> String {
    let html = without_dropped(html);
    let (mut text, mut rest) = (String::new(), html.as_str());
    while let Some(tag) = rest.find('<') {
        text.push_str(&rest[..tag]);
        let Some(end) = rest[tag + 1..].find('>') else {
            rest = &rest[tag..];
            break;
        };
        text.push_str(if end == 0 { "<>" } else { " " });
        rest = &rest[tag + end + 2..];
    }
    text.push_str(rest);
    let text = unescape(&text, false);
    let (mut out, mut rest) = (String::with_capacity(text.len()), text.trim_matches(space));
    while let Some(at) = rest.find(space) {
        out.push_str(&rest[..at]);
        let run = &rest[at..];
        let end = run.find(|c| !space(c)).unwrap_or(run.len());
        if run[..end].contains('\n') {
            out.push('\n');
        } else {
            for c in run[..end].chars() {
                let blank = matches!(c, ' ' | '\t' | '\x0b' | '\x0c');
                if !(blank && out.ends_with(' ')) {
                    out.push(if blank { ' ' } else { c });
                }
            }
        }
        rest = &run[end..];
    }
    out + rest
}

fn length(text: &str) -> usize {
    text.chars().count()
}

fn first(text: &str, limit: usize) -> &str {
    text.char_indices()
        .nth(limit)
        .map_or(text, |(at, _)| &text[..at])
}

/// The first of the longest.
fn longest<'a>(blocks: &[&'a str]) -> Option<&'a str> {
    blocks.iter().rev().max_by_key(|b| length(b)).copied()
}

/// The main region; every card of a listing page; the only article; else the whole page.
fn primary_text(cleaned: &str) -> String {
    let enough = |text: &String| length(text) >= 200;
    let main = longest(&contents(cleaned, &["main"])).map(readable);
    if let Some(text) = main.filter(enough) {
        return text;
    }
    let mut parts = contents(cleaned, &["article"]);
    if parts.len() > 1 {
        let headings = contents(cleaned, &["h1", "h2"]);
        parts.splice(0..0, headings.into_iter().take(2));
    }
    Some(distinct(&parts))
        .filter(enough)
        .unwrap_or_else(|| readable(cleaned))
}

/// The readable text of each block, blanks and repeats left out.
fn distinct(blocks: &[&str]) -> String {
    let mut seen = HashSet::new();
    let mut texts: Vec<_> = blocks.iter().map(|block| readable(block)).collect();
    texts.retain(|text| !text.is_empty() && seen.insert(text.clone()));
    texts.join("\n\n")
}

#[derive(Default)]
pub(super) struct Page {
    meta: HashMap<String, String>,
    dates: HashMap<String, String>,
    ld: Vec<Json>,
    links: Vec<String>,
    /// What script (true) and link tags load.
    pub(super) assets: Vec<(bool, String)>,
}

/// The end of the tag whose name starts at `at`, its attributes, and whether it closes itself.
fn tag(html: &str, mut at: usize) -> Option<(usize, HashMap<String, String>, bool)> {
    let blank = |b: u8| matches!(b, b'\t' | b'\n' | b'\r' | b'\x0c' | b' ');
    let bytes = html.as_bytes();
    let span = |from: usize, stop: &dyn Fn(u8) -> bool| {
        bytes[from..]
            .iter()
            .position(|b| stop(*b))
            .map(|n| from + n)
    };
    let mut attributes = HashMap::new();
    at = span(at, &|b| blank(b) || b == b'/' || b == b'>')?;
    loop {
        let start = span(at, &|b| !blank(b) && b != b'/')?;
        if bytes[start] == b'>' {
            let closed = start > at && bytes[start - 1] == b'/';
            return Some((start + 1, attributes, closed));
        }
        // A name may start with "=".
        let first = start + html[start..].chars().next()?.len_utf8();
        at = span(first, &|b| blank(b) || matches!(b, b'/' | b'=' | b'>'))?;
        let name = html[start..at].to_lowercase();
        let equals = span(at, &|b| !blank(b))?;
        let mut value = String::new();
        if bytes[equals] == b'=' {
            let from = span(equals + 1, &|b| !blank(b))?;
            let quote = bytes[from];
            let raw = if matches!(quote, b'"' | b'\'') {
                let end = span(from + 1, &|b| b == quote)?;
                at = end + 1;
                &html[from + 1..end]
            } else {
                at = span(from, &|b| blank(b) || b == b'>')?;
                &html[from..at]
            };
            value = unescape(raw, true);
        }
        attributes.insert(name, value);
    }
}

/// Where the comment text at `from` is over, past its `-->` or `--!>`.
fn comment_end(html: &str, mut from: usize) -> Option<usize> {
    while let Some(dashes) = next(html, from, "--") {
        let rest = &html[dashes + 2..];
        for (end, length) in [(">", 3), ("!>", 4)] {
            if rest.starts_with(end) {
                return Some(dashes + length);
            }
        }
        from = dashes + 1;
    }
    None
}

/// Reads tags up to the first one the page leaves unfinished.
pub(super) fn scan(html: &str) -> Page {
    let mut page = Page::default();
    let mut at = Some(0);
    while let Some(open) = at.and_then(|from| next(html, from, "<")) {
        let rest = &html[open..];
        let past = |from: usize, what: &str| next(html, from, what).map(|end| end + what.len());
        at = if rest[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
            page.tag(html, open)
        } else if rest.starts_with("</>") {
            Some(open + 3)
        } else if rest[1..].starts_with('/')
            && rest[2..].starts_with(|c: char| c.is_ascii_alphabetic())
        {
            tag(html, open + 2).map(|found| found.0)
        } else if let Some(comment) = rest.strip_prefix("<!--") {
            match comment {
                _ if comment.starts_with('>') => Some(open + 5),
                _ if comment.starts_with("->") => Some(open + 6),
                _ => comment_end(html, open + 4),
            }
        } else if rest.starts_with("<![CDATA[") {
            past(open + 9, "]]>")
        } else if rest[1..].starts_with(['!', '?', '/']) {
            past(open + 2, ">")
        } else {
            Some(open + 1)
        };
    }
    page
}

impl Page {
    fn tag(&mut self, html: &str, open: usize) -> Option<usize> {
        let (end, mut attributes, closed) = tag(html, open + 1)?;
        let name = html[open + 1..end]
            .split(['\t', '\n', '\r', '\x0c', ' ', '/', '>'])
            .next()?
            .to_ascii_lowercase();
        let mut take = |key| {
            attributes
                .remove(key)
                .filter(|value: &String| !value.is_empty())
        };
        match name.as_str() {
            "a" => self.links.extend(take("href")),
            "link" => self.assets.extend(take("href").map(|to| (false, to))),
            "script" => self.assets.extend(take("src").map(|to| (true, to))),
            "meta" => {
                let key = take("property")
                    .or_else(|| take("name"))
                    .or_else(|| take("itemprop"));
                if let Some((key, content)) = key.zip(take("content")) {
                    self.meta.insert(key.to_lowercase(), content);
                }
            }
            "time" => {
                if let Some((key, date)) = take("itemprop").zip(take("datetime")) {
                    self.dates.insert(key, date);
                }
            }
            "plaintext" if !closed => return None,
            _ => {}
        }
        if closed || !RAW.contains(&name.as_str()) {
            return Some(end);
        }
        let close = closer(html, end, &name, b"\t\n\r\x0c />")?;
        let after = tag(html, close + 2)?.0;
        if name == "script"
            && take("type").is_some_and(|kind| kind.to_lowercase() == "application/ld+json")
        {
            self.ld.extend(Json::parse(&html[end..close]).ok());
        }
        Some(after)
    }
}

/// `item[key]` unless it is missing, null, false, zero or empty.
fn given<'a>(item: &'a Json, key: &str) -> Option<&'a Json> {
    item.get(key).filter(|value| match value {
        Json::Null | Json::Bool(false) | Json::Int(0) => false,
        Json::Float(number) => *number != 0.0,
        Json::Str(text) => !text.is_empty(),
        Json::List(rows) => !rows.is_empty(),
        Json::Dict(rows) => !rows.is_empty(),
        _ => true,
    })
}

fn text(value: &Json) -> String {
    match value {
        Json::Str(text) => text.clone(),
        Json::Bool(true) => "True".into(),
        Json::Bool(false) => "False".into(),
        _ => value.dumps(false, false),
    }
}

fn collect_articles<'a>(value: &'a Json, found: &mut Vec<&'a Json>) {
    match value {
        Json::List(rows) => rows.iter().for_each(|row| collect_articles(row, found)),
        Json::Dict(_) => {
            let named = |kind: &Json| kind.as_str().is_some_and(|k| ARTICLE_TYPES.contains(&k));
            if value.get("@type").is_some_and(|kind| match kind {
                Json::List(kinds) => kinds.iter().any(named),
                kind => named(kind),
            }) {
                found.push(value);
            }
            if let Some(graph) = value.get("@graph") {
                collect_articles(graph, found);
            }
        }
        _ => {}
    }
}

/// The page an article entry says it describes, or "".
fn identity(article: &Json) -> String {
    let target = given(article, "mainEntityOfPage").or_else(|| given(article, "url"));
    match target {
        Some(Json::Dict(_)) => target.and_then(|page| given(page, "@id")),
        other => other,
    }
    .map_or_else(String::new, text)
}

fn article_metadata(raw: &str, url: &str, limit: usize) -> Vec<(&'static str, Json)> {
    let page = scan(raw);
    let mut articles = Vec::new();
    for value in &page.ld {
        collect_articles(value, &mut articles);
    }
    let here = url.trim_end_matches('/');
    let matching: Vec<_> = articles
        .iter()
        .filter(|a| identity(a).trim_end_matches('/') == here)
        .collect();
    // Lists of story cards are indexes, not a single article's provenance.
    let article = match (matching.as_slice(), articles.as_slice()) {
        ([one], _) => Some(**one),
        (_, [one]) if identity(one).is_empty() => Some(*one),
        _ => None,
    };
    let meta = |key: &str| page.meta.get(key).cloned();
    let stated = |key: &str| article.and_then(|a| given(a, key)).map(text);
    let typed =
        article.is_some() || (articles.is_empty() && meta("og:type").as_deref() == Some("article"));
    let date = |key: &str, open_graph: &str| {
        stated(key)
            .or_else(|| meta(open_graph))
            .or_else(|| meta(&key.to_lowercase()))
            .or_else(|| page.dates.get(key).cloned())
            .unwrap_or_default()
    };
    let published = date("datePublished", "article:published_time");
    let regions = [contents(raw, &["article"]), contents(raw, &["main"])];
    let scope = regions.iter().find_map(|r| longest(r)).unwrap_or(raw);
    let mut prose = distinct(&contents(&without_dropped(scope), &["p"]));
    if let Some(body) = article.and_then(|a| a.get("articleBody")?.as_str()) {
        if length(body.trim_matches(space)) > length(&prose) {
            prose = readable(body);
        }
    }
    let about = match article.and_then(|a| a.get("about")) {
        Some(Json::List(rows)) => rows.as_slice(),
        Some(one) => std::slice::from_ref(one),
        None => &[],
    };
    let events = about
        .iter()
        .filter(|e| e.get("@type").and_then(Json::as_str) == Some("Event"))
        .filter_map(|e| given(e, "startDate"));
    let string = |text: &str| Json::Str(text.into());
    vec![
        (
            "document_type",
            string(if typed { "article" } else { "unverified" }),
        ),
        (
            "title",
            Json::Str(
                stated("headline")
                    .or_else(|| meta("og:title"))
                    .unwrap_or_default(),
            ),
        ),
        ("published_date", string(&published)),
        (
            "modified_date",
            Json::Str(date("dateModified", "article:modified_time")),
        ),
        (
            "event_dates",
            Json::List(events.map(|e| Json::Str(text(e))).collect()),
        ),
        (
            "article_text",
            string(if typed { first(&prose, limit) } else { "" }),
        ),
        (
            "date_source",
            string(if typed && !published.is_empty() {
                "article-metadata"
            } else {
                ""
            }),
        ),
        (
            "links",
            Json::List(
                page.links
                    .iter()
                    .map(|href| Json::Dict(vec![("href".into(), Json::Str(join(url, href)))]))
                    .collect(),
            ),
        ),
    ]
}

/// (scheme, host part, path with parameters, query, fragment)
fn split(url: &str) -> (String, &str, &str, &str, &str) {
    let named = url.split_once(':').filter(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    });
    let (scheme, rest) = named.unwrap_or(("", url));
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (host, path) = match rest.strip_prefix("//") {
        Some(rest) => rest.split_at(rest.find('/').unwrap_or(rest.len())),
        None => ("", rest),
    };
    (scheme.to_ascii_lowercase(), host, path, query, fragment)
}

/// `urllib.parse.urljoin` for an http(s) base.
fn join(base: &str, link: &str) -> String {
    let clean = link
        .trim_start_matches(|c| c <= ' ')
        .replace(['\t', '\r', '\n'], "");
    let (base_scheme, base_host, base_path, base_query, _) = split(base);
    let (scheme, host, path, query, fragment) = split(&clean);
    if !scheme.is_empty() && scheme != base_scheme {
        return link.into();
    }
    let name = path.rfind('/').map_or(0, |cut| cut + 1);
    let end = path[name..].find(';').map_or(path.len(), |at| name + at);
    let (path, params) = path.split_at(end);
    let params = if params == ";" { "" } else { params };
    let mut parts = Vec::new();
    let (mut path, query) = if !host.is_empty() {
        (path.to_owned(), query)
    } else if path.is_empty() && params.is_empty() {
        let query = if query.is_empty() { base_query } else { query };
        (base_path.to_owned(), query)
    } else {
        let folder = base_path.rfind('/').map_or("", |cut| &base_path[..cut]);
        let relative = !path.starts_with('/');
        let mut segments: Vec<&str> = path.split('/').collect();
        if relative {
            segments.splice(0..0, folder.split('/'));
        }
        let last = segments.len() - 1;
        for (index, segment) in segments.into_iter().enumerate() {
            match segment {
                "" if relative && index > 0 && index < last => {}
                "." | ".." => {
                    if segment == ".." {
                        parts.pop();
                    }
                    if index == last {
                        parts.push("");
                    }
                }
                _ => parts.push(segment),
            }
        }
        let path = parts.join("/");
        (if path.is_empty() { "/".into() } else { path }, query)
    };
    path.push_str(params);
    let host = if host.is_empty() { base_host } else { host };
    let slash = if path.is_empty() || path.starts_with('/') {
        ""
    } else {
        "/"
    };
    let mut url = format!("{base_scheme}://{host}{slash}{path}");
    for (mark, part) in [('?', query), ('#', fragment)] {
        if !part.is_empty() {
            url.push(mark);
            url.push_str(part);
        }
    }
    url
}

struct Answer {
    status: u16,
    reason: String,
    /// Where a redirect points.
    location: Option<String>,
    body: Vec<u8>,
}

/// curl's output, given up once it has started and then stays silent for `wait` milliseconds.
struct Stream {
    pipe: ChildStdout,
    wait: i32,
    started: bool,
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let mut poll = libc::pollfd {
            fd: self.pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for a descriptor this struct owns.
        if self.started && unsafe { libc::poll(&mut poll, 1, self.wait) } == 0 {
            return Err(std::io::Error::other("timed out"));
        }
        self.started = true;
        self.pipe.read(buffer)
    }
}

/// One GET through curl, which carries the TLS; `timeout` bounds the connect and each silent stretch.
fn get(web: &Web, url: &str, timeout: f64) -> Outcome<Answer> {
    let host = split(url).1;
    if host.is_empty() {
        // curl would take the first path segment for the host.
        return Err("no host given".into());
    }
    if host.contains('@') {
        return Err("a URL with a user name is not supported".into());
    }
    if timeout.is_nan() || timeout <= 0.0 {
        return Err("the timeout must be above zero".into());
    }
    let mut child = mios_public_web::curl(web, url)?
        .args([
            "-sSgiN",
            "--http1.1",
            "--path-as-is",
            "--suppress-connect-headers",
        ])
        .args([
            "--proto",
            "=http,https",
            "-H",
            AGENT,
            "-H",
            "Accept-Encoding: identity",
            "-H",
            "Connection: close",
        ])
        .args(["-H", "Accept: text/html,text/plain;q=0.9,*/*;q=0.1"])
        .args([
            "--connect-timeout",
            &timeout.to_string(),
            "--speed-limit",
            "1",
        ])
        .args([
            "--speed-time",
            &(timeout.ceil() as u64).to_string(),
            "--url",
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("curl: {error}"))?;
    let pipe = child.stdout.take().ok_or("curl has no output")?;
    let wait = (timeout * 1000.0).ceil() as i32;
    let pipe = Stream {
        pipe,
        wait,
        started: false,
    };
    let read = read_answer(BufReader::new(pipe.take(BODY_MAX + 65_536)));
    // A refused, full or failed answer leaves curl nothing to do.
    let cut = match &read {
        Ok((answer, _)) => {
            answer.body.len() as u64 == BODY_MAX
                || (answer.status > 0 && !(200..300).contains(&answer.status))
        }
        Err(_) => true,
    };
    if cut {
        let _ = child.kill();
    }
    let done = child.wait_with_output()?;
    let (answer, sized) = read?;
    // Exit 18 is a short body; a page that stated its length is still worth reading.
    if cut || done.status.success() || (done.status.code() == Some(18) && sized) {
        return Ok(answer);
    }
    Err(mios_public_web::error_text(url, &done.stderr).into())
}

/// The answer in curl's output, and whether it stated its length.
fn read_answer(mut pipe: impl BufRead) -> Outcome<(Answer, bool)> {
    let (mut line, mut sized) = (Vec::new(), false);
    let mut answer = Answer {
        status: 0,
        reason: String::new(),
        location: None,
        body: Vec::new(),
    };
    while pipe.read_until(b'\n', &mut line)? > 0 {
        let header = line.trim_ascii();
        if header.is_empty() && answer.status >= 200 {
            break;
        }
        if header.starts_with(b"HTTP/") {
            let text = String::from_utf8_lossy(header);
            let mut words = text.splitn(3, ' ').skip(1);
            answer.status = words.next().unwrap_or_default().parse()?;
            answer.reason = words.next().unwrap_or_default().to_owned();
        } else if let Some(colon) = header.iter().position(|b| *b == b':') {
            let value = header[colon + 1..].trim_ascii();
            match header[..colon].to_ascii_lowercase().as_slice() {
                b"content-length" => sized = true,
                b"location" if answer.location.is_none() => {
                    let quoted = value.iter().map(|b| match b {
                        0x21..=0x7e => char::from(*b).to_string(),
                        _ => format!("%{b:02X}"),
                    });
                    answer.location = Some(quoted.collect());
                }
                _ => {}
            }
        }
        line.clear();
    }
    if (200..300).contains(&answer.status) {
        pipe.take(BODY_MAX).read_to_end(&mut answer.body)?;
    }
    Ok((answer, sized))
}

/// The page's text and the address it came from.
fn fetch(web: &Web, url: &str, timeout: f64) -> Outcome<(String, String)> {
    let mut address = url.to_owned();
    for _ in 0..=REDIRECTS {
        let answer = get(web, &address, timeout)?;
        match (answer.status, answer.location) {
            (200..=299, _) => {
                let raw = String::from_utf8_lossy(&answer.body).into_owned();
                return Ok((raw, address));
            }
            (301 | 302 | 303 | 307 | 308, Some(target)) => {
                address = join(&address, &target);
                let host = address.find("://").map_or(0, |at| at + 3);
                let end = address[host..].find(['/', '?', '#']);
                let end = end.map_or(address.len(), |at| host + at);
                if !address[end..].starts_with('/') {
                    address.insert(end, '/');
                }
            }
            (status, _) => return Err(format!("HTTP Error {status}: {}", answer.reason).into()),
        }
    }
    Err("too many redirects".into())
}

fn document(web: &Web, url: &str, limit: usize, timeout: f64) -> Outcome<(bool, Json)> {
    let (raw, resolved) = fetch(web, url, timeout)?;
    let content = primary_text(&without_dropped(&raw));
    let content = first(&content, limit);
    let mut rows = vec![
        ("success", Json::Bool(!content.is_empty())),
        ("url", Json::Str(url.into())),
        ("resolved_url", Json::Str(resolved.clone())),
        ("chars", Json::Int(length(content) as i64)),
        ("content", Json::Str(content.into())),
    ];
    rows.extend(article_metadata(&raw, &resolved, limit));
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.6f+00:00");
    rows.push(("fetched_at", Json::Str(now.to_string())));
    let rows = rows.into_iter().map(|(key, value)| (key.into(), value));
    Ok((!content.is_empty(), Json::Dict(rows.collect())))
}

/// `int()`: a sign and digits with single underscores between them, held within i64.
fn integer(text: &str) -> Option<i64> {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let whole = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !digits.split('_').all(whole) {
        return None;
    }
    let edge = if text.starts_with('-') {
        i64::MIN
    } else {
        i64::MAX
    };
    Some(text.replace('_', "").parse().unwrap_or(edge))
}

/// (address, limit, timeout), or None when help is asked for.
fn options(args: &[String]) -> Result<Option<(String, i64, f64)>, String> {
    let (mut url, mut limit, mut timeout) = (None, 4000, 12.0);
    let mut args = args.iter();
    let mut literal = false;
    while let Some(arg) = args.next() {
        if literal || arg == "-" || !arg.starts_with('-') {
            if url.replace(arg.trim_matches(space)).is_some() {
                return Err(format!("unrecognized arguments: {arg}"));
            }
            continue;
        }
        if arg == "--" {
            literal = true;
            continue;
        }
        let (name, inline) = match arg.strip_prefix("-n") {
            Some("") => ("--limit", None),
            Some(value) => ("--limit", Some(value.strip_prefix('=').unwrap_or(value))),
            None => arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(n, v)| (n, Some(v))),
        };
        let is = |option: &str| name.len() > 2 && option.starts_with(name);
        if inline.is_none() && (name == "-h" || is("--help")) {
            return Ok(None);
        }
        if inline.is_none() && is("--json") {
            continue;
        }
        if !is("--limit") && !is("--timeout") {
            return Err(format!("unrecognized arguments: {arg}"));
        }
        let value = inline
            .or_else(|| args.next().map(String::as_str))
            .ok_or_else(|| format!("argument {name}: expected one argument"))?
            .trim_matches(space);
        let bad = |_| format!("argument {name}: invalid value: '{value}'");
        if is("--limit") {
            limit = integer(value).ok_or_else(|| bad(()))?;
        } else {
            timeout = value.parse().map_err(|_| bad(()))?;
        }
    }
    let url = url.ok_or("the following arguments are required: url")?;
    Ok(Some((url.into(), limit, timeout)))
}

fn main(args: &[String]) -> i32 {
    crate::support::quiet_pipe();
    let (mut url, limit, timeout) = match options(args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            println!(
                "{USAGE}\n\nPrints one JSON object: readable text, links and stated article dates.\n\n  \
                 url                  URL to fetch and extract readable text\n  \
                 -n, --limit LIMIT    characters of text to keep (default 4000, at least 200)\n  \
                 --timeout TIMEOUT    seconds to connect, and to wait on a silent server (default 12)\n  \
                 --json               accepted; the output is always JSON"
            );
            return 0;
        }
        Err(error) => {
            eprintln!("{USAGE}\nmios-web-extract: error: {error}");
            return 2;
        }
    };
    if !url.starts_with("http://") && !url.starts_with("https://") {
        url.insert_str(0, "https://");
    }
    let limit = usize::try_from(limit).unwrap_or(0).max(200);
    let (success, out) = document(&WEB, &url, limit, timeout).unwrap_or_else(|error| {
        let string = |text: &str| Json::Str(text.into());
        let rows = vec![
            ("success".into(), Json::Bool(false)),
            ("url".into(), string(&url)),
            (
                "error".into(),
                Json::Str(format!("extract failed: {error}")),
            ),
            ("content".into(), string("")),
        ];
        (false, Json::Dict(rows))
    });
    println!("{}", out.dumps(false, false));
    i32::from(!success)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn markup_addresses_and_numbers_read_as_in_python() {
        let html = "<!--><!-- <a href=no> --><?pi <a href=pi>?><a href=1><a href=3/><a foo=\"x\"href=\"5\">\
                    <style><a href=s></STYLE ><a =href=8 href=\"9><a>\"></ a href=x><a href=10";
        assert_eq!(scan(html).links, ["1", "3/", "5", "9><a>"]);
        // Many comments take linear time.
        let html = "<!---->".repeat(200_000) + "<!--a--!><!-- - -- ---><a href=1>";
        let start = Instant::now();
        assert_eq!(scan(&html).links, ["1"]);
        assert!(start.elapsed().as_secs() < 20);

        assert_eq!(
            readable("\u{1c} a \u{85} b\t\t c \n\n\n d\u{a0}\n e < g <> h &nbsp; &lt;b&gt; <nav>x</nav><nav>i"),
            "a \u{85} b c\nd\ne h \u{a0} <b> i"
        );
        for (text, attribute, expected) in [
            (
                "&gtrsim;&centerdot;&ltimes;&nGt;&nGtx;&langle;&div &gt5 &Bfr;&zwnj;",
                false,
                "\u{2273}\u{b7}\u{22c9}\u{226b}\u{20d2}&nGtx;\u{27e8}&div >5 \u{1d505}\u{200c}",
            ),
            (
                "&copy=1&copy &gtrsim &div;",
                true,
                "&copy=1\u{a9} &gtrsim \u{f7}",
            ),
        ] {
            assert_eq!(unescape(text, attribute), expected, "{text}");
        }
        for (link, joined) in [
            ("..", "http://h/"),
            ("../../c/./", "http://h/c/"),
            ("?q", "http://h/a/b?q"),
            ("#", "http://h/a/b?z"),
            ("..;p", "http://h/;p"),
            ("c;?q", "http://h/a/c?q"),
            ("//i?", "http://i"),
            ("mailto:x", "mailto:x"),
        ] {
            assert_eq!(join("http://h/a/b?z#f", link), joined, "{link}");
        }
        for (text, number) in [
            ("+1_000", Some(1000)),
            ("-99999999999999999999", Some(i64::MIN)),
            ("", None),
            ("1__0", None),
            ("_1", None),
            ("1_", None),
            ("+-1", None),
            ("3.5", None),
        ] {
            assert_eq!(integer(text), number, "{text}");
        }

        // A list of story cards is not an article.
        let html = r#"<script type="application/ld+json">[{"@type":"Article","url":"o",
            "datePublished":"2026-01-01"}]</script><meta property="og:type" content="article"><p>x"#;
        let rows = article_metadata(html, "http://h/", 200);
        for (key, value) in [("document_type", "unverified"), ("published_date", "")] {
            let row = (key, Json::Str(value.into()));
            assert!(rows.contains(&row), "{key}: {rows:?}");
        }
        // Publication, modification and event dates stay apart, and a page that is loading has no text.
        let dated = |published: &str, modified: &str| {
            format!(
                r#"<script type="application/ld+json">{{"@type":"NewsArticle","mainEntityOfPage":{{"@id":"http://h/"}},
                "datePublished":"{published}","dateModified":"{modified}","about":{{"@type":"Event","startDate":"2026-11-03"}}}}
                </script><article><p>x</p></article>"#
            )
        };
        let loading = format!(
            r#"<meta property="og:type" content="article"><meta property="article:published_time" content="2026-11-03">
            <main><div role="progressbar" aria-busy="true">{}</div></main>"#,
            "Loading ".repeat(120)
        );
        for (label, html, dates, article) in [
            (
                "old",
                dated("2024-01-02", "2026-11-03"),
                ["2024-01-02", "2026-11-03"],
                "x",
            ),
            ("loading", loading, ["2026-11-03", ""], ""),
            ("event-only", dated("", ""), ["", ""], "x"),
        ] {
            let rows = article_metadata(&html, "http://h/", 200);
            for (key, value) in [
                ("document_type", "article"),
                ("published_date", dates[0]),
                ("modified_date", dates[1]),
                ("article_text", article),
            ] {
                let row = (key, Json::Str(value.into()));
                assert!(rows.contains(&row), "{label}, {key}: {rows:?}");
            }
            let event = (label != "loading").then(|| Json::Str("2026-11-03".into()));
            let events = ("event_dates", Json::List(event.into_iter().collect()));
            assert!(rows.contains(&events), "{label}: {rows:?}");
        }
    }

    #[test]
    fn a_page_is_fetched_through_redirects_and_failures_are_errors() {
        let prose = "Measured &eacute;t&eacute &notit; &#8217;q&#x92; it. ".repeat(9);
        let html = format!(
            "<head><title><a href=no></title><script type=\"application/ld+json\">{}</script></head>\
             <nav>menu</nav><article><p>{prose}</p><p>two</p></article><a href='../y?a&amp;b#'>",
            r#"{"@graph":[{"@type":["X","Report"],"headline":"H","datePublished":"2026-11-03",
               "about":{"@type":"Event","startDate":"2026-10-10"}}]}"#
        );
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let inside = format!("http://{}", server.server_addr());
        let base = inside.replace("127.0.0.1", "localhost");
        let secret = format!("{inside}/secret");
        let web = Web {
            exceptions: &|| vec!["localhost".into()],
            proxy: &|_| None,
        };
        let proxied = Web {
            exceptions: &Vec::new,
            proxy: &|_| Some(inside.clone()),
        };
        std::thread::spawn(move || {
            for request in server.incoming_requests() {
                let (status, location, body) = match request.url() {
                    "/old" => (302_u16, "/a/b/new?x=1", ""),
                    "/a/b/new?x=1" => (200, "", html.as_str()),
                    "/gone" => (404, "", "<p>no</p>"),
                    "/loop" => (302, "/loop", ""),
                    "/file" => (302, "file:///etc/passwd", ""),
                    "/named" => (302, "file://localhost/etc/passwd", ""),
                    "/ftp" => (302, "ftp://localhost/x", ""),
                    "/inside" => (302, secret.as_str(), ""),
                    // As a proxy.
                    "http://1.1.1.1/d" => (200, "", "<main>through"),
                    "http://1.1.1.1/in" => (302, secret.as_str(), ""),
                    "1.1.1.1:443" => (501, "", ""),
                    other => panic!("{other}"),
                };
                let header = tiny_http::Header::from_bytes("Location", location).unwrap();
                let reply = tiny_http::Response::from_string(body)
                    .with_status_code(status)
                    .with_header(header);
                let _ = request.respond(reply);
            }
        });

        let (success, out) = document(&web, &format!("{base}/old"), 200, 5.0).unwrap();
        assert!(success);
        let text = "Measured été ¬it; ’q’ it. ".repeat(9);
        let text = Json::Str(first(&text, 200).into());
        assert_eq!(out.get("content"), Some(&text));
        let expected = format!(
            "\"document_type\": \"article\", \"title\": \"H\", \"published_date\": \"2026-11-03\", \
             \"modified_date\": \"\", \"event_dates\": [\"2026-10-10\"], \"article_text\": {}, \
             \"date_source\": \"article-metadata\", \"links\": [{{\"href\": \"{base}/a/y?a&b\"}}], ",
            text.dumps(false, false)
        );
        assert!(out.dumps(false, false).contains(&expected), "{out:?}");
        let resolved = format!("{base}/a/b/new?x=1");
        assert_eq!(out.get("resolved_url"), Some(&Json::Str(resolved)));

        let refusal = " is an address inside this machine or its networks";
        // The server panics on a request for /secret or for a private page.
        for (web, url, expected) in [
            (&web, format!("{base}/gone"), "HTTP Error 404: Not Found"),
            (&web, format!("{base}/loop"), "too many redirects"),
            (&web, format!("{base}/file"), "no host given"),
            (&web, format!("{base}/named"), "unknown url type: file"),
            (&web, format!("{base}/ftp"), "unknown url type: ftp"),
            // curl alone would contact 127.0.0.1 here.
            (&web, "http:///127.0.0.1:1/".into(), "no host given"),
            (&web, format!("{base}/inside"), refusal),
            (&web, format!("{inside}/secret"), refusal),
            (&web, inside.replace("127.0.0.1", "127.1"), refusal),
            (&web, "http://localhost:1/".into(), " to localhost port 1 "),
            // A local proxy may be used, but not to go inside; the page's name need not resolve here.
            (&proxied, "http://169.254.169.254/e".into(), refusal),
            (&proxied, "https://169.254.169.254/e".into(), refusal),
            (&proxied, "http://1.1.1.1/in".into(), refusal),
            (&proxied, "https://1.1.1.1/d".into(), "501"),
        ] {
            let error = fetch(web, &url, 5.0).unwrap_err().to_string();
            assert!(error.contains(expected), "{url}: {error}");
        }
        let page = fetch(&proxied, "http://1.1.1.1/d", 5.0).unwrap().0;
        assert_eq!(page, "<main>through");
        assert_eq!(main(&["-n".into(), "x".into(), "u".into()]), 2);
        assert_eq!(main(&[format!("{inside}/secret")]), 1);

        // A body that stalls times out.
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://localhost:{}/", server.local_addr().unwrap().port());
        std::thread::spawn(move || {
            let (mut peer, _) = server.accept().unwrap();
            let _ = peer.read(&mut [0; 4096]);
            let answer = b"HTTP/1.1 200 OK\r\n\r\n<p>partial</p>";
            let _ = std::io::Write::write_all(&mut peer, answer);
            std::thread::sleep(Duration::from_secs(30));
        });
        let start = Instant::now();
        assert_eq!(get(&web, &url, 1.0).err().unwrap().to_string(), "timed out");
        assert!(start.elapsed().as_secs() < 5);
    }
}
