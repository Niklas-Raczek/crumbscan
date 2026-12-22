// For banners no rule knows, in many languages: looks for a button with a fitting text inside
// of something that looks like a banner and talks about cookies. Runs in the same isolated
// world as autoconsent. Returns whether something was clicked.
((choice) => {
    const terms = (text) => text.trim().split(/\s*[|\n]\s*/);
    // Every term counts at the beginning of a word, with a `$` only as a whole word.
    // Languages without spaces between words are searched as they are.
    const pattern = (text) => new RegExp(
        terms(text)
            .map((term) => term.replace(/\$$/, '(?![\\p{L}\\p{M}])'))
            .map((term) => (/^[\p{sc=Latin}\p{sc=Cyrillic}\p{sc=Greek}]/u.test(term) ? `(?<![\\p{L}\\p{M}])(?:${term})` : term))
            .join('|'),
        'u',
    );

    const TOPIC = new RegExp(terms(`
        cookie | consent | gdpr | privacy | tracking | personal data
        datenschutz | einwilligung | zustimm | confidentialité | vie privée | traceurs | témoins
        privacidad | privacidade | riservatezza | galetes | kakor | informasjonskaps | vafrakök
        eväste | küpsis | sīkdat | sīkfail | slapuk | ciasteczk | piškot | kolačić | süti | çerez
        prywatno | soukrom | súkrom | confidențial | biscuiți | fianá
        куки | печеньк | бисквитк | колачи | конфиденциальн | конфіденційн | поверителност
        απορρήτου | μπισκότ | クッキー | プライバシー | 쿠키 | 개인정보 | 隐私 | 隱私
        ملفات تعريف الارتباط | الكوكيز | الخصوصية | کوکی | עוגיות | קוקיז | פרטיות | कुकी | गोपनीयता | คุกกี้ | ความเป็นส่วนตัว
    `).join('|'), 'u');

    const REJECT = pattern(`
        reject | decline | deny | refuse | only$ | disagree | disallow | don['’]t | do not$ | without$ | opt[- ]out
        no,? thanks | necessary | essential | required | mandatory
        ablehn | lehne | verweiger | nicht$ | ohne$ | notwendig | erforderlich | essen[zt]iell | technisch | widersprech | nur$
        refus | rejet | sans$ | nécessaire | essentiel | n['’]accepte | interdire
        rechaz | no acept | no acepto | necesari | esencial | imprescindibl | deneg | sin$
        rifiut | non accett | non accons | senza$ | necessari | essenzial | nega | declin
        rejeit | recus | não$ | necessári | essencia | sem$
        weiger | afwijz | wijs$ | niet$ | noodzakelijk | essentiël | zonder$ | alleen$
        odrzu | odmaw | odmów | nie$ | niezbędn | konieczn | tylko$ | bez$
        odmít | zamít | nesouhlas | nezbytn | nutné | pouze$ | jen$ | odmiet | zamiet | nesúhlas | nevyhnutn | iba$
        elutas | visszautas | nem$ | szükséges | csak$ | refuz | respinge | nu accept | nu sunt | necesar | strict
        odbij | odbac | ne$ | nužn | neophodn | samo$ | zavrni | zavrač | nujn
        avvisa | neka$ | avböj | inte$ | nödvändig | endast$ | bara$ | afvis | nægt | ikke$ | nødvendig | kun$ | avvis | avslå
        hylkää | kiellä | älä | en hyväksy | välttämättöm | pakollis | vain$
        keeldu | lükka | ei$ | vajalik | hädavajalik | ainult$ | noraid | nepiekr | atteik | nepiecieš | obligāt | tikai$
        atmes | nesutin | atsisak | būtin | privalom | tik$
        reddet | kabul etm | izin verme | gerekli | zorunlu | yalnızca$ | sadece$ | rebutj | denega | necessàri | hafna$ | nauðsynleg | refuzo
        отклон | отказ | не$ | необходим | обязательн | только$ | відхил | відмов | необхідн | обов | лише$ | тільки$
        отхвърл | само$ | одбиј | неопходн | одбие
        απόρριψη | απορρίπτω | άρνηση | δεν$ | απαραίτητ | αναγκαί | μόνο$
        拒否 | しない | 必須 | 必要 | 受け入れない | のみ | 拒绝 | 拒絕 | 不同意 | 不接受 | 仅 | 僅 | 거부 | 거절 | 않 | 안 함 | 필수
        رفض | أرفض | لا أوافق | الضرورية | فقط | رد کردن | נדחה | דחה | דחייה | דחיית | סירוב | לא | הכרחי | חיוני | अस्वीकार | आवश्यक | असहमत | केवल
        tolak | menolak | tidak | diperlukan | hanya | từ chối | không | cần thiết | chỉ | ปฏิเสธ | ไม่ | จำเป็น
    `);

    const ACCEPT = pattern(`
        accept | agree | i agree | allow | got it | i understand | understood | enable all | consent
        akzeptier | zustimmen | stimme zu | ich stimme | stimmen zu | einverstanden | erlaub | zulassen | verstanden | annehmen
        j['’]accept | d['’]accord | autoris | compris | j['’]ai compris
        acept | de acuerdo | permit | entendido | accett | acconsent | consenti | va bene | ho capito
        aceit | concordo | entendi | akkoord | toestaan | begrepen
        akceptuj | zaakceptuj | zgadzam | zgoda | wyrażam zgodę | zezw | rozumiem
        přijm | přijím | souhlas | povolit | rozumím | prijať | prijím | súhlas | povoliť
        elfogad | engedélyez | hozzájárul | rendben | értem | sunt de acord | permite | am înțeles
        prihva | slažem | dopusti | razumijem | razumem | sprejm | strinjam | dovoli
        godkänn | tillåt | jag förstår | tillad | godkend | godta | aksepter | tillat | jeg forstår
        hyväksy | salli | selvä | nõustu | luban | luba | aktsepteeri | saan aru
        piekrītu | pieņem | atļaut | apstiprin | sapratu | sutinku | priim | leisti | supratau | patvirtin
        kabul | izin ver | onayl | anladım | d['’]acord | permet | samþykk | leyfa | prano
        принять | принима | соглас | разреш | понятно | прийня | прийма | погодж | дозвол | зрозуміло
        приемам | приеми | съглас | разбрах | прихва | слажем | прифа
        αποδοχή | αποδέχομαι | συμφωνώ | επιτρ | το κατάλαβα | εντάξει
        同意 | 許可 | 承諾 | 了承 | 受け入れ | 接受 | 允许 | 允許 | 知道了 | 동의 | 수락 | 허용
        قبول | أوافق | موافق | أقبل | السماح | موافقم | می‌پذیرم | מסכים | מאשר | אישור | קבל | אשר | הבנתי | स्वीकार | सहमत | अनुमति
        terima | setuju | izinkan | benarkan | mengerti | chấp nhận | đồng ý | cho phép | ยอมรับ | ยินยอม | อนุญาต | ตกลง
    `);
    const ACCEPT_EXACTLY = /^(ok|okay|oké|ок|확인|确定|確定)$/u;
    // "Accept selection" is the second best choice.
    const SELECTION = pattern(`
        select | auswahl | ausgewählt | sélect | choix | selec | selez | scelt | wybran | výběr | vybran
        výber | kiválaszt | valitud | valitse | valda | valgte | utvalg | выбран | обран | избран | επιλ | 选 | 選
    `);

    // These lead to more questions, not to a decision.
    const MORE = pattern(`
        setting | preference | manage | customi[sz]e | option | configur | policy | learn | more | detail | show | close
        change | modif | edit | adjust | revoke | withdraw | update | review
        änder | bearbeit | widerruf | zurückzieh | cambi | alterar | retirer | revoc | wijzig | intrek | zmie[nń] | zmodyfik | wycof
        změn | zmen | odvol | módosít | visszavon | schimb | retrage | promijen | promen | spremen | ändra | återkalla | ændr | endre
        tilbagekald | trekk | muuta | peruuta | muuda | mainīt | keisti | değiştir | geri | измен | отозв | змін | відклик | промен | αλλαγ | ανάκλ
        einstell | anpass | verwalt | mehr | richtlinie | erklärung | konfigur | anzeig | schlie[sß]
        paramètre | paramétr | personnalis | gérer | gestion | politique | préféren | en savoir
        ajuste | personaliz | preferenc | política | más | gestisci | impostaz | preferenz | personalizz | informativa
        defini[çc] | gerir | gerenc | mais | instelling | voorkeur | beheer | aanpass | meer
        ustawie | zarządzaj | dostosuj | więcej | polityk | nastaven | uprav | přizpůsob | podrobn | více | viac
        beállítás | testre | továb | setări | setăr | personaliz | mai mult | postavk | prilagod | više | nastavitv | več
        inställ | anpassa | hantera | mer$ | indstil | tilpas | innstil | asetuk | muokkaa | lisää | seaded | iestatīj | nustatym | ayar | özelleştir | stilling
        настро | управл | подробн | параметр | налашт | докладн | повеќе | подеш | ρυθμίσ | προσαρμ | περισσότερ
        設定 | 詳細 | カスタマイズ | 変更 | 撤回 | 更改 | 修改 | 撤销 | 변경 | 철회 | 设置 | 設置 | 管理 | 了解更多 | 自定义 | 설정 | 관리 | 자세히
        إعدادات | تخصيص | المزيد | تنظیمات | הגדרות | התאמה | मोर | सेटिंग | pengaturan | tetapan | cài đặt | tùy chỉnh | ตั้งค่า
    `);

    const classify = (text) => {
        if (!text || text.length > 80 || MORE.test(text)) return null;
        if (REJECT.test(text)) return 'reject';
        return ACCEPT.test(text) || ACCEPT_EXACTLY.test(text) ? 'accept' : null;
    };
    const textOf = (element) => {
        const text = element.innerText || element.value || element.getAttribute('aria-label') || '';
        return String(text).toLowerCase().replace(/[\s\u00a0]+/g, ' ').replace(/^[^\p{L}]+|[^\p{L}\p{M}]+$/gu, '');
    };

    const isVisible = (element) => {
        const { width, height } = element.getBoundingClientRect();
        return width > 0 && height > 0 && element.checkVisibility({ opacityProperty: true, visibilityProperty: true });
    };
    // A click must neither lead to another page nor send what someone could have typed.
    const isHarmless = (element) => {
        if (element.closest('form')?.querySelector('input:is([type=text], [type=email], [type=password], [type=tel], :not([type])), textarea')) return false;
        const link = element.closest('a[href]');
        return !link || link.protocol === 'javascript:' || (link.host === location.host && link.pathname === location.pathname);
    };

    const looksLikeBanner = (element) =>
        element.matches('dialog, [role=dialog], [role=alertdialog], [aria-modal=true]')
        || /cookie|consent|gdpr|dsgvo/i.test(`${element.id} ${element.getAttribute('class')}`)
        || ['fixed', 'sticky'].includes(getComputedStyle(element).position);
    const isInBanner = (button) => {
        let element = button;
        while (element && element !== document.body && element !== document.documentElement) {
            if (element !== button && looksLikeBanner(element)) {
                const text = String(element.innerText).toLowerCase();
                if (text.length < 8000 && TOPIC.test(text)) return true;
            }
            element = element.parentElement ?? element.getRootNode().host;
        }
        return false;
    };

    const buttons = [];
    const collect = (root) => {
        for (const element of root.querySelectorAll('*')) {
            if (element.shadowRoot) collect(element.shadowRoot);
            if (element.matches('button, a, [role=button], input[type=button], input[type=submit]')) buttons.push(element);
        }
    };
    collect(document);

    const found = buttons.filter((button) =>
        classify(textOf(button)) === choice && isVisible(button) && isHarmless(button) && isInBanner(button));
    const best = found.find((button) => !SELECTION.test(textOf(button))) ?? found[0];
    best?.click();
    return Boolean(best);
})
