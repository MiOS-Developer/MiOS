package io.mios.portal;

/** Small offline English gesture decoder. The vocabulary is a project-authored list of common words. */
final class MiOSSwipeDecoder {
    private static final String[] WORDS = (
        "a about across actually add after again against ago all almost along already also always am an and another " +
        "any anyone anything are around as ask at away back bad be because become been before being below best better " +
        "between big both bring build but by call can care case change check city clean close code cold come could " +
        "day days dear decide different do does done down during each early easy end enough even every everyone " +
        "example extra eye face fact far fast feel few find fine first five follow food for form four free friend from " +
        "full game get give go going good great group had half hand hard has have he head hear hello help her here " +
        "high him his hold home hope hot hour how however i idea if important in inside install into is it its just " +
        "keep key keyboard kind know large last late later leave left less let life like line little live local long " +
        "look love low made main make man many may me mean message might mind minute more most move much must my " +
        "name near need never new next nice night no node not now number of off old on once one only open or other " +
        "our out over own page part people phone place plan play please point power press pretty problem project put " +
        "quick quite rather read ready real really remember right room run safe said same saw say screen second see " +
        "seem send service set she short should show side since small so some someone something soon source space " +
        "start stay still stop such sure take talk task test text than thank thanks that the their them then there " +
        "these they thing think this those though three through time today together too top touch try turn two under " +
        "until up us use used using very wait want was way we well were what when where which while who why will " +
        "with without word words work working world would write yes yet you your swipe glass desktop android terminal"
    ).split(" ");

    private MiOSSwipeDecoder() {}

    static String decode(String crossed) {
        if (crossed == null || crossed.length() > 40) return null;
        String trace = collapse(crossed);
        if (trace.length() < 2) return null;
        String bestWord = null;
        int best = Integer.MAX_VALUE;
        int second = Integer.MAX_VALUE;
        for (String word : WORDS) {
            if (word.length() < 2 || word.length() > trace.length() + 2
                    || word.charAt(0) != trace.charAt(0)
                    || word.charAt(word.length() - 1) != trace.charAt(trace.length() - 1)) continue;
            String expected = collapse(word);
            if (trace.length() > 3 * expected.length() + 3) continue;
            int score = pathCost(trace, expected);
            int incidentalBudget = Math.max(0, trace.length() - expected.length()) * 3;
            if (score > incidentalBudget + (expected.length() >= 5 ? 13 : 0)) continue;
            if (score < best) {
                second = best;
                best = score;
                bestWord = word;
            } else if (score < second) {
                second = score;
            }
        }
        // Missing a letter costs more than crossing an incidental key. Refuse a nearly tied result.
        if (bestWord == null
                || second - best < 3) return null;
        return bestWord;
    }

    static String collapse(String value) {
        StringBuilder out = new StringBuilder();
        char last = 0;
        for (int i = 0; i < value.length(); i++) {
            char ch = value.charAt(i);
            if (ch != last) out.append(ch);
            last = ch;
        }
        return out.toString();
    }

    private static int pathCost(String trace, String word) {
        int[] previous = new int[word.length() + 1];
        int[] current = new int[previous.length];
        for (int j = 1; j < previous.length; j++) previous[j] = j * 10;
        for (int i = 1; i <= trace.length(); i++) {
            current[0] = i * 3;
            for (int j = 1; j <= word.length(); j++) {
                int replace = trace.charAt(i - 1) == word.charAt(j - 1) ? 0 : 13;
                current[j] = Math.min(previous[j] + 3,
                        Math.min(current[j - 1] + 10, previous[j - 1] + replace));
            }
            int[] swap = previous;
            previous = current;
            current = swap;
        }
        return previous[word.length()];
    }
}
